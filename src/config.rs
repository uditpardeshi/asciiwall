//! Persistent configuration, live render options, wallpaper library, and Windows autostart helper.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU8, Ordering};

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

#[derive(Clone)]
pub struct LibraryItem {
    pub name: String,
    pub source_path: PathBuf,
    pub asc_path: Option<PathBuf>,
    pub mode: WallpaperMode,
    pub preset_idx: usize,
    pub color_idx: usize,
}

#[derive(Clone)]
pub struct AppConfig {
    pub pause_on_battery: bool,
    pub pause_on_fullscreen: bool,
    pub autostart: bool,
    pub restore_on_startup: bool,
    pub selection_box: bool,
    pub sw_decode: bool,
    pub apply_anim: bool,
    pub check_updates: bool,
    pub match_screen_res: bool,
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
            sw_decode: false,
            apply_anim: true,
            check_updates: true,
            match_screen_res: false,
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
    pub sw_decode: AtomicBool,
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
            sw_decode: AtomicBool::new(cfg.sw_decode),
            opacity: AtomicU8::new(cfg.opacity.clamp(30, 100)),
            brightness: AtomicU8::new(cfg.brightness.clamp(40, 160)),
            fps_cap: AtomicU16::new(cfg.fps_cap),
        }
    }

    pub fn update_from_config(&self, cfg: &AppConfig) {
        self.pause_on_battery.store(cfg.pause_on_battery, Ordering::Relaxed);
        self.pause_on_fullscreen.store(cfg.pause_on_fullscreen, Ordering::Relaxed);
        self.selection_box.store(cfg.selection_box, Ordering::Relaxed);
        self.sw_decode.store(cfg.sw_decode, Ordering::Relaxed);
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

pub fn screen_opt_cache_for(source: &Path, target_w: u32, target_h: u32) -> PathBuf {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    source.to_string_lossy().hash(&mut h);
    if let Ok(meta) = std::fs::metadata(source) {
        meta.len().hash(&mut h);
        if let Ok(m) = meta.modified() {
            if let Ok(d) = m.duration_since(std::time::UNIX_EPOCH) {
                d.as_secs().hash(&mut h);
            }
        }
    }
    let dir = data_dir().join("screen_cache");
    let _ = std::fs::create_dir_all(&dir);
    dir.join(format!("opt_{:016x}_{}x{}.mp4", h.finish(), target_w, target_h))
}

pub fn asc_cache_for(source: &Path) -> PathBuf {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    source.to_string_lossy().hash(&mut h);
    data_dir().join(format!("wall_{:016x}.asc", h.finish()))
}

pub fn load_config() -> AppConfig {
    let mut cfg = AppConfig::default();
    let Ok(text) = std::fs::read_to_string(data_dir().join("config.txt")) else {
        return cfg;
    };
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        let v = v.trim();
        match k.trim() {
            "pause_on_battery" => cfg.pause_on_battery = v != "0",
            "pause_on_fullscreen" => cfg.pause_on_fullscreen = v != "0",
            "autostart" => cfg.autostart = v == "1",
            "restore_on_startup" => cfg.restore_on_startup = v != "0",
            "selection_box" => cfg.selection_box = v != "0",
            "sw_decode" => cfg.sw_decode = v == "1",
            "apply_anim" => cfg.apply_anim = v != "0",
            "check_updates" => cfg.check_updates = v != "0",
            "match_screen_res" => cfg.match_screen_res = v == "1",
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
    cfg
}

pub fn save_config(cfg: &AppConfig) {
    let mut out = String::new();
    out.push_str(&format!("pause_on_battery={}\n", u8::from(cfg.pause_on_battery)));
    out.push_str(&format!("pause_on_fullscreen={}\n", u8::from(cfg.pause_on_fullscreen)));
    out.push_str(&format!("autostart={}\n", u8::from(cfg.autostart)));
    out.push_str(&format!("restore_on_startup={}\n", u8::from(cfg.restore_on_startup)));
    out.push_str(&format!("selection_box={}\n", u8::from(cfg.selection_box)));
    out.push_str(&format!("sw_decode={}\n", u8::from(cfg.sw_decode)));
    out.push_str(&format!("apply_anim={}\n", u8::from(cfg.apply_anim)));
    out.push_str(&format!("check_updates={}\n", u8::from(cfg.check_updates)));
    out.push_str(&format!("match_screen_res={}\n", u8::from(cfg.match_screen_res)));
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
    let _ = std::fs::write(data_dir().join("config.txt"), out);
}

pub fn load_library() -> Vec<LibraryItem> {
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
        items.push(LibraryItem {
            name: parts[0].to_string(),
            source_path: PathBuf::from(parts[1]),
            asc_path,
            mode: WallpaperMode::from_str(parts[3]),
            preset_idx: parts[4].parse().unwrap_or(0),
            color_idx: parts[5].parse().unwrap_or(0),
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
            "{name}\t{src}\t{asc}\t{}\t{}\t{}\n",
            item.mode.as_str(),
            item.preset_idx,
            item.color_idx
        ));
    }
    let _ = std::fs::write(data_dir().join("library.txt"), out);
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
