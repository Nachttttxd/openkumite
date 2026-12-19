//! Custom Vulkan driver import + crash-safe loading (Android only UI; this
//! module itself is platform-independent so its importer can be unit-tested
//! on the host).
//!
//! Accepted inputs (one importer, three formats):
//! - `.adpkg.zip` / `.zip` with `meta.json` (AdrenoTools package shape, also
//!   used by Mali PanVK packs): the `.so` named by `libraryName` is stored.
//! - Plain `.zip` without `meta.json`: exactly one arm64 `.so` inside.
//! - Raw `.so`: stored as-is, name = filename.
//!
//! Storage (app-private internal storage only, never external):
//! ```text
//! <internal>/custom-driver/
//!   driver.json     DriverInfo as stored (name/vendor/libraryName/...)
//!   meta.json       the package's meta.json, when it had one
//!   lib/<libraryName>
//!   driver.conf     line 1: absolute path of lib/<libraryName> (shim reads it)
//!   driver_attempt  crash marker: written before loading, cleared after the
//!                   first successful frame; still present at next launch =>
//!                   the driver is auto-disabled and the system driver boots
//! ```
//!
//! Loading paths differ by GPU vendor, chosen by the *device* vendor, not
//! the file extension:
//! - Mali and Adreno alike: libadrenotools loads the imported ICD in its
//!   linker namespace (plain dlopen is namespace-blocked, proven 2026-12-19);
//!   the shim route is retained in wgpu-hal only as dead fallback code and
//!   its `vk_icdGetInstanceProcAddr` (fallback: system `libvulkan.so`).
//! - Adreno: libadrenotools `adrenotools_open_libvulkan(...,
//!   ADRENOTOOLS_DRIVER_CUSTOM, hookLibDir = nativeLibraryDir,
//!   customDriverDir = <internal>/custom-driver/lib, customDriverName =
//!   libraryName)` inside vendored wgpu-hal; needs the adrenotools hook
//!   libraries bundled in the APK (packaging/android/build.sh copies them
//!   when present). See IMPLEMENTATION.md for what is unverified there.

use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};

/// Extracted-size cap for a driver package (~64 MiB; PanVK/Turnip are ~10-25).
pub const MAX_DRIVER_BYTES: u64 = 64 * 1024 * 1024;
const DIR: &str = "custom-driver";
const MARKER: &str = "driver_attempt";
const STAGE: &str = "stage.txt";

/// Synchronous stage marker: overwrite + fsync internal and beside-log
/// copies at each stage, so the crash stage survives process death.
pub fn write_stage_pub(stage: &str) { write_stage(stage); }
fn write_stage(stage: &str) {
    for key in ["OPENKUMITE_DRIVER_STAGE_FILE", "OPENKUMITE_DRIVER_STAGE_FILE2"] {
        if let Ok(path) = std::env::var(key) {
            if let Ok(mut f) = std::fs::File::create(&path) {
                use std::io::Write as _;
                let _ = writeln!(f, "{stage}");
                let _ = f.flush();
                let _ = f.sync_all();
            }
        }
    }
    log::info!("custom driver stage marker: {stage}");
}

fn read_stage(internal: &Path) -> String {
    std::fs::read_to_string(driver_dir(internal).join(STAGE))
        .or_else(|_| std::env::var("OPENKUMITE_DRIVER_STAGE_FILE2").map_err(std::io::Error::other).and_then(std::fs::read_to_string))
        .unwrap_or_default()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Vendor {
    Mali,
    Adreno,
    Unknown,
}

impl Vendor {
    pub fn label(self) -> &'static str {
        match self {
            Vendor::Mali => "Mali",
            Vendor::Adreno => "Adreno",
            Vendor::Unknown => "unknown vendor",
        }
    }
    /// Classify from a package's `vendor` field / library name, or from a
    /// GPU adapter name ("Mali-G57", "Adreno (TM) 619", ...).
    pub fn classify(s: &str) -> Vendor {
        let s = s.to_ascii_lowercase();
        if s.contains("adreno") || s.contains("turnip") || s.contains("freedreno") || s.contains("qualcomm") {
            Vendor::Adreno
        } else if s.contains("mali") || s.contains("panvk") || s.contains("panfrost") || s.contains("arm") {
            Vendor::Mali
        } else {
            Vendor::Unknown
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DriverInfo {
    pub name: String,
    pub author: Option<String>,
    pub package_version: Option<String>,
    pub vendor: Vendor,
    pub driver_version: Option<String>,
    pub min_api: Option<u32>,
    pub library_name: String,
    /// Stored but not loaded (user removed it for next launch, or a crash
    /// auto-disabled it). `crash_disabled` distinguishes the two for the UI.
    pub disabled: bool,
    pub crash_disabled: bool,
}

impl DriverInfo {
    pub fn row_label(&self) -> String {
        match &self.driver_version {
            Some(v) => format!("{} v{v}", self.name),
            None => self.name.clone(),
        }
    }
}

pub fn driver_dir(internal: &Path) -> PathBuf {
    internal.join(DIR)
}

pub fn stored(internal: &Path) -> Option<DriverInfo> {
    let text = std::fs::read_to_string(driver_dir(internal).join("driver.json")).ok()?;
    serde_json::from_str(&text).ok()
}

fn save(internal: &Path, info: &DriverInfo) -> Result<(), String> {
    let dir = driver_dir(internal);
    std::fs::create_dir_all(dir.join("lib")).map_err(|e| e.to_string())?;
    let json = serde_json::to_string_pretty(info).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("driver.json"), json).map_err(|e| e.to_string())?;
    // The shim's config: absolute path of the imported ICD, then its name.
    let lib = dir.join("lib").join(&info.library_name);
    std::fs::write(dir.join("driver.conf"), format!("{}\n{}\n", lib.display(), info.name)).map_err(|e| e.to_string())?;
    Ok(())
}

/// arm64 ELF check: magic, ELFCLASS64, little-endian, e_machine = AArch64.
pub fn is_arm64_elf(bytes: &[u8]) -> bool {
    bytes.len() >= 20
        && &bytes[0..4] == b"\x7fELF"
        && bytes[4] == 2 // ELFCLASS64
        && bytes[5] == 1 // little-endian
        && u16::from_le_bytes([bytes[18], bytes[19]]) == 183 // EM_AARCH64
}

fn plain_name(name: &str) -> Option<String> {
    // A bare filename only: no separators, no traversal, not hidden.
    let n = name.trim();
    if n.is_empty() || n.contains('/') || n.contains('\\') || n.starts_with('.') {
        return None;
    }
    Some(n.to_string())
}

/// Import `src` (the file the picker copied into internal storage) under its
/// display name. On success the driver is stored enabled, to apply at next
/// launch. Errors are plain sentences for the UI.
pub fn import(src: &Path, display_name: &str, internal: &Path, device_api: Option<u32>, device_vendor: Vendor) -> Result<DriverInfo, String> {
    let lower = display_name.to_ascii_lowercase();
    let input_len = std::fs::metadata(src).map(|m| m.len()).unwrap_or(0);
    if input_len == 0 {
        return Err("That file is empty.".into());
    }
    if input_len > MAX_DRIVER_BYTES {
        return Err(format!("That file is too big for a driver ({} MB, limit {} MB).", input_len / 1_000_000, MAX_DRIVER_BYTES / 1_000_000));
    }
    let (info, lib_bytes, meta_json) = if lower.ends_with(".so") {
        let bytes = std::fs::read(src).map_err(|e| e.to_string())?;
        if !is_arm64_elf(&bytes) {
            return Err("That .so is not an arm64 library, so this device cannot load it.".into());
        }
        let library_name = plain_name(display_name).ok_or("That filename cannot be used.")?;
        let info = DriverInfo {
            name: library_name.clone(),
            author: None,
            package_version: None,
            vendor: Vendor::classify(&library_name),
            driver_version: None,
            min_api: None,
            library_name,
            disabled: false,
            crash_disabled: false,
        };
        (info, bytes, None)
    } else if lower.ends_with(".zip") {
        import_zip(src, device_api)?
    } else {
        return Err("Choose a driver package: a .zip, .adpkg.zip or .so file.".into());
    };
    // Vendor mismatch: refuse rather than crash-loop (unknown either side is
    // allowed; the marker still protects the first load).
    if device_vendor != Vendor::Unknown && info.vendor != Vendor::Unknown && device_vendor != info.vendor {
        return Err(format!("That is a {} driver, but this device's GPU is {}. It was not stored.", info.vendor.label(), device_vendor.label()));
    }
    if let (Some(min), Some(api)) = (info.min_api, device_api) {
        if min > api {
            return Err(format!("That driver needs Android API {min} or newer; this device is API {api}. It was not stored."));
        }
    }
    // Store via a staging folder, swapped in only once everything validated.
    let dir = driver_dir(internal);
    let staging = internal.join("custom-driver.new");
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(staging.join("lib")).map_err(|e| e.to_string())?;
    std::fs::write(staging.join("lib").join(&info.library_name), &lib_bytes).map_err(|e| e.to_string())?;
    if let Some(meta) = &meta_json {
        let _ = std::fs::write(staging.join("meta.json"), meta);
    }
    let old = internal.join("custom-driver.old");
    let _ = std::fs::remove_dir_all(&old);
    if dir.exists() {
        std::fs::rename(&dir, &old).map_err(|e| e.to_string())?;
    }
    std::fs::rename(&staging, &dir).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_dir_all(&old);
    save(internal, &info)?;
    log::info!(
        "custom driver stored: name={:?} vendor={:?} libraryName={:?} driverVersion={:?} minApi={:?} (applies next launch)",
        info.name,
        info.vendor,
        info.library_name,
        info.driver_version,
        info.min_api
    );
    Ok(info)
}

fn import_zip(src: &Path, device_api: Option<u32>) -> Result<(DriverInfo, Vec<u8>, Option<Vec<u8>>), String> {
    let file = std::fs::File::open(src).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipArchive::new(file).map_err(|_| "That file is not a readable .zip.".to_string())?;
    // First pass: names only — Magisk rejection and zip-slip before reading.
    let mut names: Vec<String> = Vec::new();
    let mut total: u64 = 0;
    for i in 0..zip.len() {
        let entry = zip.by_index(i).map_err(|e| e.to_string())?;
        let raw = entry.name().map_err(|e| e.to_string())?.into_owned();
        let base = raw.rsplit('/').next().unwrap_or("");
        if base == "module.prop" || raw.starts_with("META-INF/") {
            return Err("That is a Magisk/module zip (a root system module), not a per-app driver package. Choose the emulator driver pack (.adpkg.zip) instead.".into());
        }
        if entry.enclosed_name().is_none() {
            return Err(format!("That zip holds an unsafe path ({raw}); it was not stored."));
        }
        total = total.saturating_add(entry.size());
        if total > MAX_DRIVER_BYTES {
            return Err(format!("That package unpacks to more than {} MB; it was not stored.", MAX_DRIVER_BYTES / 1_000_000));
        }
        names.push(raw);
    }
    let read_entry = |zip: &mut zip::ZipArchive<std::fs::File>, name: &str| -> Result<Vec<u8>, String> {
        let mut entry = zip.by_name(name).map_err(|e| e.to_string())?;
        let mut bytes = Vec::with_capacity(entry.size() as usize);
        entry.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        Ok(bytes)
    };
    // meta.json at the root or one folder deep (the shallowest).
    let meta_name = names.iter().filter(|n| n.rsplit('/').next() == Some("meta.json") && n.matches('/').count() <= 1).min_by_key(|n| n.len()).cloned();
    if let Some(meta_name) = meta_name {
        let meta_bytes = read_entry(&mut zip, &meta_name)?;
        let meta: serde_json::Value = serde_json::from_slice(&meta_bytes).map_err(|_| "That package's meta.json is not valid JSON.".to_string())?;
        let get = |k: &str| meta.get(k).and_then(|v| v.as_str()).map(str::to_string);
        let library_name = get("libraryName").ok_or("That package's meta.json names no libraryName.")?;
        let library_name = plain_name(&library_name).ok_or("That package's libraryName is not a plain filename.")?;
        // The named library must actually be in the zip (beside meta.json or
        // anywhere by basename).
        let prefix = meta_name.strip_suffix("meta.json").unwrap_or("");
        let entry_name = [format!("{prefix}{library_name}"), library_name.clone()]
            .into_iter()
            .find(|n| names.iter().any(|x| x == n))
            .or_else(|| names.iter().find(|x| x.rsplit('/').next() == Some(library_name.as_str())).cloned())
            .ok_or_else(|| format!("That package's meta.json names {library_name}, but the zip does not hold it."))?;
        let lib_bytes = read_entry(&mut zip, &entry_name)?;
        if !is_arm64_elf(&lib_bytes) {
            return Err(format!("{library_name} in that package is not an arm64 library, so this device cannot load it."));
        }
        let min_api = meta.get("minApi").and_then(|v| v.as_u64()).map(|v| v as u32);
        if let (Some(min), Some(api)) = (min_api, device_api) {
            if min > api {
                return Err(format!("That driver needs Android API {min} or newer; this device is API {api}. It was not stored."));
            }
        }
        let vendor = Vendor::classify(&format!("{} {}", get("vendor").unwrap_or_default(), library_name));
        let info = DriverInfo {
            name: get("name").unwrap_or_else(|| library_name.clone()),
            author: get("author"),
            package_version: get("packageVersion"),
            vendor,
            driver_version: get("driverVersion"),
            min_api,
            library_name,
            disabled: false,
            crash_disabled: false,
        };
        Ok((info, lib_bytes, Some(meta_bytes)))
    } else {
        // Plain zip: exactly one arm64 .so.
        let sos: Vec<&String> = names.iter().filter(|n| n.to_ascii_lowercase().ends_with(".so")).collect();
        if sos.is_empty() {
            return Err("That zip holds no driver library (.so) and no meta.json.".into());
        }
        if sos.len() > 1 {
            return Err("That zip holds more than one .so and no meta.json to say which is the driver.".into());
        }
        let entry_name = sos[0].clone();
        let library_name = plain_name(entry_name.rsplit('/').next().unwrap_or("")).ok_or("That library's filename cannot be used.")?;
        let lib_bytes = read_entry(&mut zip, &entry_name)?;
        if !is_arm64_elf(&lib_bytes) {
            return Err(format!("{library_name} in that zip is not an arm64 library, so this device cannot load it."));
        }
        let info = DriverInfo {
            name: library_name.clone(),
            author: None,
            package_version: None,
            vendor: Vendor::classify(&library_name),
            driver_version: None,
            min_api: None,
            library_name,
            disabled: false,
            crash_disabled: false,
        };
        Ok((info, lib_bytes, None))
    }
}

/// REMOVE: delete the stored driver (takes effect next launch; the running
/// process keeps whatever it already loaded).
pub fn remove(internal: &Path) {
    let _ = std::fs::remove_dir_all(driver_dir(internal));
    log::info!("custom driver removed (system driver from next launch)");
}

/// Re-enable after a crash auto-disable (or a manual disable).
pub fn reenable(internal: &Path) -> Option<DriverInfo> {
    let mut info = stored(internal)?;
    info.disabled = false;
    info.crash_disabled = false;
    let _ = std::fs::remove_file(driver_dir(internal).join(MARKER));
    save(internal, &info).ok()?;
    log::info!("custom driver re-enabled: {:?} (applies next launch)", info.name);
    Some(info)
}

#[derive(Debug)]
pub enum LoadPlan {
    /// Boot on the system driver. `notice` is shown on the row / as a message.
    System { notice: Option<String> },
    /// Mali shim route: env for vendored wgpu-hal + the shim's config.
    Shim { info: DriverInfo },
    /// Adreno route: env for vendored wgpu-hal's adrenotools hook.
    AdrenoTools { info: DriverInfo },
}

/// Decide loading at startup, before any renderer is created. Handles the
/// crash marker: a marker left by the previous launch auto-disables the
/// driver. Otherwise, an enabled driver gets a fresh marker (cleared by
/// [`note_first_frame`]) and the env vars vendored wgpu-hal reads.
///
/// `native_lib_dir` is the activity's `applicationInfo.nativeLibraryDir`
/// (where the APK's extracted .so files live: the shim and, when bundled,
/// the adrenotools hook libraries).
pub fn prepare_load(internal: &Path, native_lib_dir: Option<&Path>, device_vendor: Vendor) -> LoadPlan {
    let dir = driver_dir(internal);
    let Some(mut info) = stored(internal) else {
        return LoadPlan::System { notice: None };
    };
    if dir.join(MARKER).exists() {
        // Previous launch never reached a first frame with this driver.
        let _ = std::fs::remove_file(dir.join(MARKER));
        info.disabled = true;
        info.crash_disabled = true;
        let _ = save(internal, &info);
        log::error!("custom driver {:?} crashed last start — disabled, booting on system driver", info.name);
        log::error!("previous custom driver stage marker: {}", read_stage(internal).trim());
        log::error!("previous session log: openkumite-log-prev.txt beside openkumite-log.txt — send both logs");
        return LoadPlan::System { notice: Some(format!("Custom driver {} crashed last start — disabled. System driver in use.", info.name)) };
    }
    if info.disabled {
        return LoadPlan::System { notice: None };
    }
    if device_vendor != Vendor::Unknown && info.vendor != Vendor::Unknown && device_vendor != info.vendor {
        log::error!("custom driver {:?} is for {} but this GPU is {} — not loading it", info.name, info.vendor.label(), device_vendor.label());
        return LoadPlan::System { notice: Some(format!("Stored driver {} is for {}, not this device's {}. Not loaded.", info.name, info.vendor.label(), device_vendor.label())) };
    }
    let lib = dir.join("lib").join(&info.library_name);
    if !lib.is_file() {
        log::error!("custom driver library missing: {}", lib.display());
        return LoadPlan::System { notice: Some("The stored custom driver file is missing — system driver in use.".into()) };
    }
    // Marker first: if loading (or the first frames) kills the process, the
    // next launch sees it and auto-disables. Sync best-effort.
    if let Ok(f) = std::fs::File::create(dir.join(MARKER)) {
        let _ = f.sync_all();
    }
    let native = native_lib_dir.map(|p| p.display().to_string()).unwrap_or_default();
    std::env::set_var("OPENKUMITE_DRIVER_CONF", dir.join("driver.conf"));
    std::env::set_var("OPENKUMITE_DRIVER_MARKER", dir.join(MARKER));
    std::env::set_var("OPENKUMITE_DRIVER_STAGE_FILE", dir.join(STAGE));
    write_stage(&format!("prepare: loading {:?} libraryName={:?}", info.name, info.library_name));
    log::info!(
        "custom driver loading: name={:?} vendor={:?} libraryName={:?} driverVersion={:?} deviceVendor={:?} lib={}",
        info.name,
        info.vendor,
        info.library_name,
        info.driver_version,
        device_vendor,
        lib.display()
    );
    // Both vendors go through libadrenotools: plain dlopen of an ICD is
    // blocked by Android linker namespaces for private system libs
    // (proven: PanVK shim route fell back to vendor Mali, 2026-12-19).
    // Emulators load Turnip and PanVK the same way.
    let _ = native_lib_dir;
    std::env::set_var("OPENKUMITE_DRIVER_MODE", "adrenotools");
    std::env::set_var("OPENKUMITE_DRIVER_NATIVE_DIR", &native);
    std::env::set_var("OPENKUMITE_DRIVER_CUSTOM_DIR", format!("{}/", dir.join("lib").display())); // libadrenotools concatenates dir+name, slash required
    std::env::set_var("OPENKUMITE_DRIVER_CUSTOM_NAME", &info.library_name);
    std::env::set_var("OPENKUMITE_DRIVER_TMP_DIR", format!("{}/", internal.join("custom-driver-tmp").display()));
    LoadPlan::AdrenoTools { info }
}

/// First successful frame rendered: the driver survived startup, clear the
/// crash marker. Called from kumite_render (env-gated, once).
pub fn note_first_frame(internal: &Path) {
    let marker = driver_dir(internal).join(MARKER);
    if marker.exists() {
        let _ = std::fs::remove_file(&marker);
        log::info!("custom driver: first frame OK, crash marker cleared");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn elf(machine: u16) -> Vec<u8> {
        let mut b = vec![0u8; 64];
        b[0..4].copy_from_slice(b"\x7fELF");
        b[4] = 2;
        b[5] = 1;
        b[18..20].copy_from_slice(&machine.to_le_bytes());
        b
    }

    #[test]
    fn elf_check() {
        assert!(is_arm64_elf(&elf(183)));
        assert!(!is_arm64_elf(&elf(62))); // x86-64
        assert!(!is_arm64_elf(b"not elf"));
    }

    #[test]
    fn vendor_classify() {
        assert_eq!(Vendor::classify("Mali-G57"), Vendor::Mali);
        assert_eq!(Vendor::classify("Adreno (TM) 619"), Vendor::Adreno);
        assert_eq!(Vendor::classify("vulkan.turnip.so"), Vendor::Adreno);
        assert_eq!(Vendor::classify("libvulkan_panfrost.so"), Vendor::Mali);
    }
}
