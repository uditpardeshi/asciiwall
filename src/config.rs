//! Persistent configuration, wallpaper library, and Windows autostart registry helper.

use std::path::{Path, PathBuf};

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
            last_source: None,
            last_asc: None,
            last_mode: WallpaperMode::Original,
            last_color: 0,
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
        match k.trim() {
            "pause_on_battery" => cfg.pause_on_battery = v.trim() != "0",
            "pause_on_fullscreen" => cfg.pause_on_fullscreen = v.trim() != "0",
            "autostart" => cfg.autostart = v.trim() == "1",
            "last_source" if !v.trim().is_empty() => cfg.last_source = Some(PathBuf::from(v.trim())),
            "last_asc" if !v.trim().is_empty() => cfg.last_asc = Some(PathBuf::from(v.trim())),
            "last_mode" => cfg.last_mode = WallpaperMode::from_str(v.trim()),
            "last_color" => cfg.last_color = v.trim().parse().unwrap_or(0),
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
        // Seed with cached current.asc if present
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
