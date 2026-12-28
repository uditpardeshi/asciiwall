//! Persistent atomic configuration, video RAM profiles, live render options,
//! wallpaper library, cache management, and Windows autostart helper.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU8, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub const DEFAULT_SCREEN_CACHE_LIMIT_BYTES: u64 = 256 * 1024 * 1024; // 256 MB LRU cap

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WallpaperMode {
    Original,
    Ascii,
}

impl WallpaperMode {
    pub fn as_str(self) -> &'static str {
        match self {
            WallpaperMode::Original => "Original",
            WallpaperMode::Ascii => "ASCII",
        }
    }

    pub fn from_str(s: &str) -> Self {
        if s.eq_ignore_ascii_case("Original") {
            WallpaperMode::Original
        } else {
            WallpaperMode::Ascii
        }
    }
}

/// Video playback quality/RAM profile for Original mode.
/// `Balanced720p` is the honest public default: caps GPU decode pools to avoid
/// 100-280 MB 1080p/4K DXVA allocations while staying near 0-2% CPU.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum VideoProfile {
    Balanced720p,
    UltraLow540p,
    FullHd1080p,
    Native,
}

impl VideoProfile {
    pub const ALL: [VideoProfile; 4] = [
        VideoProfile::Balanced720p,
        VideoProfile::UltraLow540p,
        VideoProfile::FullHd1080p,
        VideoProfile::Native,
    ];

    pub fn as_id(self) -> &'static str {
        match self {
            VideoProfile::Balanced720p => "720p_hw",
            VideoProfile::UltraLow540p => "540p_sw",
            VideoProfile::FullHd1080p => "1080p_hw",
            VideoProfile::Native => "native_hw",
        }
    }

    pub fn from_id(s: &str) -> Self {
        match s.trim() {
            "540p_sw" => VideoProfile::UltraLow540p,
            "1080p_hw" => VideoProfile::FullHd1080p,
            "native_hw" => VideoProfile::Native,
            _ => VideoProfile::Balanced720p,
        }
    }

    pub fn idx(self) -> usize {
        match self {
            VideoProfile::Balanced720p => 0,
            VideoProfile::UltraLow540p => 1,
            VideoProfile::FullHd1080p => 2,
            VideoProfile::Native => 3,
        }
    }

    pub fn from_idx(idx: usize) -> Self {
        Self::ALL.get(idx).copied().unwrap_or(VideoProfile::Balanced720p)
    }

    pub fn label(self) -> &'static str {
        match self {
            VideoProfile::Balanced720p => "Balanced 720p (HW decode)",
            VideoProfile::UltraLow540p => "Ultra-Low RAM 540p (SW decode)",
            VideoProfile::FullHd1080p => "Full HD 1080p (HW decode)",
            VideoProfile::Native => "Native Original (HW, highest RAM)",
        }
    }

    pub fn short_tag(self) -> &'static str {
        match self {
            VideoProfile::Balanced720p => "720p",
            VideoProfile::UltraLow540p => "540p",
            VideoProfile::FullHd1080p => "1080p",
            VideoProfile::Native => "RAW",
        }
    }

    pub fn prefers_sw_decode(self) -> bool {
        matches!(self, VideoProfile::UltraLow540p)
    }

    /// Returns the 16px-aligned `(max_w, max_h)` cap for this profile relative to monitor bounds,
    /// or `None` for `Native`.
    pub fn max_bounds(self, scr_w: u32, scr_h: u32) -> Option<(u32, u32)> {
        let (cw, ch) = match self {
            VideoProfile::Balanced720p => (scr_w.min(1280), scr_h.min(720)),
            VideoProfile::UltraLow540p => (scr_w.min(960), scr_h.min(540)),
            VideoProfile::FullHd1080p => (scr_w.min(1920), scr_h.min(1072)),
            VideoProfile::Native => return None,
        };
        Some(((cw & !15).max(320), (ch & !15).max(240)))
    }
}

#[derive(Clone)]
pub struct LibraryItem {
    pub name: String,
    pub source_path: PathBuf,
    pub asc_path: Option<PathBuf>,
    pub mode: WallpaperMode,
    pub preset_idx: usize,
    pub color_idx: usize,
    pub video_profile: VideoProfile,
}

#[derive(Clone)]
pub struct AppConfig {
    pub pause_on_battery: bool,
    pub pause_on_fullscreen: bool,
    pub autostart: bool,
    pub restore_on_startup: bool,
    pub selection_box: bool,
    pub apply_anim: bool,
    pub check_updates: bool,
    pub default_video_profile: VideoProfile,
    pub opacity: u8,
    pub brightness: u8,
    pub fps_cap: u16,
    pub default_mode: WallpaperMode,
    pub last_source: Option<PathBuf>,
    pub last_asc: Option<PathBuf>,
    pub last_mode: WallpaperMode,
    pub last_color: usize,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            pause_on_battery: true,
            pause_on_fullscreen: true,
            autostart: false,
            restore_on_startup: true,
            selection_box: true,
            apply_anim: true,
            check_updates: true,
            default_video_profile: VideoProfile::Balanced720p,
            opacity: 100,
            brightness: 100,
            fps_cap: 0,
            default_mode: WallpaperMode::Original,
            last_source: None,
            last_asc: None,
            last_mode: WallpaperMode::Original,
            last_color: 0,
        }
    }
}

/// Shared atomic settings read directly by the wallpaper render threads so Settings apply live.
pub struct LiveOptions {
    pub pause_on_battery: AtomicBool,
    pub pause_on_fullscreen: AtomicBool,
    pub selection_box: AtomicBool,
    pub opacity: AtomicU8,
    pub brightness: AtomicU8,
    pub fps_cap: AtomicU16,
}

impl LiveOptions {
    pub fn from_config(cfg: &AppConfig) -> Self {
        Self {
            pause_on_battery: AtomicBool::new(cfg.pause_on_battery),
            pause_on_fullscreen: AtomicBool::new(cfg.pause_on_fullscreen),
            selection_box: AtomicBool::new(cfg.selection_box),
            opacity: AtomicU8::new(cfg.opacity.clamp(30, 100)),
            brightness: AtomicU8::new(cfg.brightness.clamp(40, 160)),
            fps_cap: AtomicU16::new(cfg.fps_cap),
        }
    }

    pub fn update_from_config(&self, cfg: &AppConfig) {
        self.pause_on_battery.store(cfg.pause_on_battery, Ordering::Relaxed);
        self.pause_on_fullscreen.store(cfg.pause_on_fullscreen, Ordering::Relaxed);
        self.selection_box.store(cfg.selection_box, Ordering::Relaxed);
        self.opacity.store(cfg.opacity.clamp(30, 100), Ordering::Relaxed);
        self.brightness.store(cfg.brightness.clamp(40, 160), Ordering::Relaxed);
        self.fps_cap.store(cfg.fps_cap, Ordering::Relaxed);
    }

    pub fn alpha_byte(&self) -> u8 {
        let pct = self.opacity.load(Ordering::Relaxed).clamp(30, 100) as u32;
        ((pct * 255 + 50) / 100).clamp(76, 255) as u8
    }

    pub fn brightness_scale(&self) -> f32 {
        (self.brightness.load(Ordering::Relaxed).clamp(40, 160) as f32) / 100.0
    }

    pub fn effective_fps(&self, native_fps: f64) -> f64 {
        let cap = self.fps_cap.load(Ordering::Relaxed) as f64;
        if cap > 0.0 {
            native_fps.min(cap).max(1.0)
        } else {
            native_fps.max(1.0)
        }
    }
}

pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join("asciiwall");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn shader_cache_dir() -> PathBuf {
    let dir = data_dir().join("shaders");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn screen_cache_dir() -> PathBuf {
    let dir = data_dir().join("screen_cache");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn write_atomic(path: &Path, content: &str) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, content)?;
    if path.exists() {
        let _ = std::fs::remove_file(path);
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

pub fn screen_opt_cache_for(source: &Path, target_w: u32, target_h: u32, profile: VideoProfile) -> PathBuf {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    source.to_string_lossy().hash(&mut h);
    if let Ok(meta) = std::fs::metadata(source) {
        meta.len().hash(&mut h);
        if let Ok(m) = meta.modified() {
            if let Ok(d) = m.duration_since(UNIX_EPOCH) {
                d.as_secs().hash(&mut h);
            }
        }
    }
    screen_cache_dir().join(format!(
        "opt_{:016x}_{}_{}x{}.mp4",
        h.finish(),
        profile.as_id(),
        target_w,
        target_h
    ))
}

pub fn asc_cache_for(source: &Path) -> PathBuf {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    source.to_string_lossy().hash(&mut h);
    data_dir().join(format!("wall_{:016x}.asc", h.finish()))
}

/// Returns `(screen_cache_bytes, asc_cache_bytes, file_count)`.
pub fn cache_stats() -> (u64, u64, usize) {
    let mut opt_bytes = 0u64;
    let mut asc_bytes = 0u64;
    let mut count = 0usize;
    if let Ok(entries) = std::fs::read_dir(screen_cache_dir()) {
        for e in entries.flatten() {
            if let Ok(m) = e.metadata() {
                if m.is_file() {
                    opt_bytes = opt_bytes.saturating_add(m.len());
                    count += 1;
                }
            }
        }
    }
    if let Ok(entries) = std::fs::read_dir(data_dir()) {
        for e in entries.flatten() {
            let p = e.path();
            if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("asc")) {
                if let Ok(m) = e.metadata() {
                    if m.is_file() {
                        asc_bytes = asc_bytes.saturating_add(m.len());
                        count += 1;
                    }
                }
            }
        }
    }
    (opt_bytes, asc_bytes, count)
}

/// Removes cached transcoded videos and temporary `.part`/`.tmp.mp4` files. Returns bytes freed.
pub fn clear_screen_cache() -> u64 {
    let mut freed = 0u64;
    if let Ok(entries) = std::fs::read_dir(screen_cache_dir()) {
        for e in entries.flatten() {
            let p = e.path();
            if let Ok(m) = e.metadata() {
                if m.is_file() && std::fs::remove_file(&p).is_ok() {
                    freed = freed.saturating_add(m.len());
                }
            }
        }
    }
    freed = freed.saturating_add(cleanup_orphaned_parts());
    freed
}

/// Removes leftover `.part` and `.tmp.mp4` files from interrupted runs.
pub fn cleanup_orphaned_parts() -> u64 {
    let mut freed = 0u64;
    for dir in [data_dir(), screen_cache_dir()] {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for e in entries.flatten() {
                let p = e.path();
                let name = p
                    .file_name()
                    .map(|n| n.to_string_lossy().to_ascii_lowercase())
                    .unwrap_or_default();
                if name.ends_with(".part") || name.ends_with(".tmp.mp4") || name.ends_with(".tmp") {
                    if let Ok(m) = e.metadata() {
                        if m.is_file() && std::fs::remove_file(&p).is_ok() {
                            freed = freed.saturating_add(m.len());
                        }
                    }
                }
            }
        }
    }
    freed
}

/// Keeps `screen_cache` below `max_bytes` by evicting oldest files first.
pub fn prune_screen_cache(max_bytes: u64) {
    let mut files: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut total = 0u64;
    if let Ok(entries) = std::fs::read_dir(screen_cache_dir()) {
        for e in entries.flatten() {
            let p = e.path();
            if let Ok(m) = e.metadata() {
                if m.is_file() {
                    let len = m.len();
                    let mod_t = m.modified().unwrap_or(UNIX_EPOCH);
                    total = total.saturating_add(len);
                    files.push((p, len, mod_t));
                }
            }
        }
    }
    if total <= max_bytes {
        return;
    }
    files.sort_by_key(|(_, _, t)| *t);
    for (p, len, _) in files {
        if total <= max_bytes {
            break;
        }
        if std::fs::remove_file(&p).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}

pub fn load_config() -> AppConfig {
    let mut cfg = AppConfig::default();
    let Ok(text) = std::fs::read_to_string(data_dir().join("config.txt")) else {
        return cfg;
    };
    let mut saw_profile = false;
    let mut legacy_sw = false;
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        let v = v.trim();
        match k.trim() {
            "pause_on_battery" => cfg.pause_on_battery = v != "0",
            "pause_on_fullscreen" => cfg.pause_on_fullscreen = v != "0",
            "autostart" => cfg.autostart = v == "1",
            "restore_on_startup" => cfg.restore_on_startup = v != "0",
            "selection_box" => cfg.selection_box = v != "0",
            "apply_anim" => cfg.apply_anim = v != "0",
            "check_updates" => cfg.check_updates = v != "0",
            "video_profile" => {
                cfg.default_video_profile = VideoProfile::from_id(v);
                saw_profile = true;
            }
            "sw_decode" => legacy_sw = v == "1",
            "opacity" => cfg.opacity = v.parse::<u8>().unwrap_or(100).clamp(30, 100),
            "brightness" => cfg.brightness = v.parse::<u8>().unwrap_or(100).clamp(40, 160),
            "fps_cap" => cfg.fps_cap = v.parse::<u16>().unwrap_or(0),
            "default_mode" => cfg.default_mode = WallpaperMode::from_str(v),
            "last_source" if !v.is_empty() => cfg.last_source = Some(PathBuf::from(v)),
            "last_asc" if !v.is_empty() => cfg.last_asc = Some(PathBuf::from(v)),
            "last_mode" => cfg.last_mode = WallpaperMode::from_str(v),
            "last_color" => cfg.last_color = v.parse().unwrap_or(0),
            _ => {}
        }
    }
    if !saw_profile && legacy_sw {
        cfg.default_video_profile = VideoProfile::UltraLow540p;
    }
    cfg
}

pub fn save_config(cfg: &AppConfig) {
    let mut out = String::new();
    out.push_str(&format!("pause_on_battery={}\n", u8::from(cfg.pause_on_battery)));
    out.push_str(&format!("pause_on_fullscreen={}\n", u8::from(cfg.pause_on_fullscreen)));
    out.push_str(&format!("autostart={}\n", u8::from(cfg.autostart)));
    out.push_str(&format!("restore_on_startup={}\n", u8::from(cfg.restore_on_startup)));
    out.push_str(&format!("selection_box={}\n", u8::from(cfg.selection_box)));
    out.push_str(&format!("apply_anim={}\n", u8::from(cfg.apply_anim)));
    out.push_str(&format!("check_updates={}\n", u8::from(cfg.check_updates)));
    out.push_str(&format!("video_profile={}\n", cfg.default_video_profile.as_id()));
    out.push_str(&format!("opacity={}\n", cfg.opacity.clamp(30, 100)));
    out.push_str(&format!("brightness={}\n", cfg.brightness.clamp(40, 160)));
    out.push_str(&format!("fps_cap={}\n", cfg.fps_cap));
    out.push_str(&format!("default_mode={}\n", cfg.default_mode.as_str()));
    if let Some(p) = &cfg.last_source {
        out.push_str(&format!("last_source={}\n", p.to_string_lossy()));
    }
    if let Some(p) = &cfg.last_asc {
        out.push_str(&format!("last_asc={}\n", p.to_string_lossy()));
    }
    out.push_str(&format!("last_mode={}\n", cfg.last_mode.as_str()));
    out.push_str(&format!("last_color={}\n", cfg.last_color));
    let _ = write_atomic(&data_dir().join("config.txt"), &out);
}

pub fn load_library(default_profile: VideoProfile) -> Vec<LibraryItem> {
    let mut items = Vec::new();
    let Ok(text) = std::fs::read_to_string(data_dir().join("library.txt")) else {
        let legacy = data_dir().join("current.asc");
        if legacy.is_file() {
            items.push(LibraryItem {
                name: "Cached ASCII Wallpaper".into(),
                source_path: legacy.clone(),
                asc_path: Some(legacy),
                mode: WallpaperMode::Ascii,
                preset_idx: 0,
                color_idx: 0,
                video_profile: default_profile,
            });
        }
        return items;
    };
    for line in text.lines() {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() < 6 {
            continue;
        }
        let asc_path = if parts[2].is_empty() {
            None
        } else {
            Some(PathBuf::from(parts[2]))
        };
        let video_profile = parts
            .get(6)
            .map(|s| VideoProfile::from_id(s))
            .unwrap_or(default_profile);
        items.push(LibraryItem {
            name: parts[0].to_string(),
            source_path: PathBuf::from(parts[1]),
            asc_path,
            mode: WallpaperMode::from_str(parts[3]),
            preset_idx: parts[4].parse().unwrap_or(0),
            color_idx: parts[5].parse().unwrap_or(0),
            video_profile,
        });
    }
    items
}

pub fn save_library(items: &[LibraryItem]) {
    let mut out = String::new();
    for item in items {
        let name = item.name.replace(['\t', '\n', '\r'], " ");
        let src = item.source_path.to_string_lossy().replace(['\t', '\n', '\r'], "");
        let asc = item
            .asc_path
            .as_ref()
            .map(|p| p.to_string_lossy().replace(['\t', '\n', '\r'], ""))
            .unwrap_or_default();
        out.push_str(&format!(
            "{name}\t{src}\t{asc}\t{}\t{}\t{}\t{}\n",
            item.mode.as_str(),
            item.preset_idx,
            item.color_idx,
            item.video_profile.as_id()
        ));
    }
    let _ = write_atomic(&data_dir().join("library.txt"), &out);
}

#[cfg(windows)]
pub fn set_windows_autostart(enable: bool) {
    use windows::core::{w, PCWSTR};
    use windows::Win32::System::Registry::{
        RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
        KEY_SET_VALUE, REG_SZ,
    };
    unsafe {
        let mut hkey = HKEY::default();
        let subkey = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey, Some(0), KEY_SET_VALUE, &mut hkey).is_err() {
            return;
        }
        let val_name = w!("asciiwall");
        if enable {
            if let Ok(exe) = std::env::current_exe() {
                let cmd = format!("\"{}\" --autostart", exe.to_string_lossy());
                let wcmd: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();
                let bytes = std::slice::from_raw_parts(
                    wcmd.as_ptr().cast::<u8>(),
                    wcmd.len() * 2,
                );
                let _ = RegSetValueExW(hkey, val_name, Some(0), REG_SZ, Some(bytes));
            }
        } else {
            let _ = RegDeleteValueW(hkey, PCWSTR(val_name.as_ptr()));
        }
        let _ = RegCloseKey(hkey);
    }
}
