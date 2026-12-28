//! Zero-dependency GitHub release update checker and self-updater using Windows built-in curl.exe.

use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const RELEASES_API: &str = "https://api.github.com/repos/uditpardeshi/asciiwall/releases/latest";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone)]
pub struct UpdateInfo {
    pub version: String,
    pub download_url: String,
    pub is_setup: bool,
}

fn parse_semver(tag: &str) -> Option<(u32, u32, u32)> {
    let trimmed = tag.trim().trim_start_matches(['v', 'V']);
    let mut parts = trimmed.split('.').map(|p| {
        let digits: String = p.chars().take_while(|c| c.is_ascii_digit()).collect();
        digits.parse::<u32>().unwrap_or(0)
    });
    let maj = parts.next()?;
    let min = parts.next().unwrap_or(0);
    let pat = parts.next().unwrap_or(0);
    Some((maj, min, pat))
}

fn is_newer(remote: &str, current: &str) -> bool {
    match (parse_semver(remote), parse_semver(current)) {
        (Some(r), Some(c)) => r > c,
        _ => false,
    }
}

fn extract_json_string(json: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let idx = json.find(&needle)?;
    let rest = &json[idx + needle.len()..];
    let colon = rest.find(':')?;
    let val = rest[colon + 1..].trim_start();
    let quoted = val.strip_prefix('"')?;
    let mut out = String::new();
    let mut escaped = false;
    for ch in quoted.chars() {
        if escaped {
            out.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            return Some(out);
        } else {
            out.push(ch);
        }
    }
    None
}

fn find_asset_url(json: &str, exact_name: &str) -> Option<String> {
    let needle = format!("\"browser_download_url\"");
    let mut search = json;
    while let Some(pos) = search.find(&needle) {
        let tail = &search[pos..];
        if let Some(url) = extract_json_string(tail, "browser_download_url") {
            let lower = url.to_ascii_lowercase();
            let target = exact_name.to_ascii_lowercase();
            if lower.ends_with(&format!("/{target}")) {
                return Some(url);
            }
        }
        search = &search[pos + needle.len()..];
    }
    None
}

/// Checks GitHub Releases API once using built-in Windows `curl.exe`.
/// Returns `Ok(Some(UpdateInfo))` if a newer version exists, `Ok(None)` if up to date.
pub fn check_for_update() -> Result<Option<UpdateInfo>, String> {
    let out = Command::new("curl.exe")
        .args([
            "-fsSL",
            "--max-time",
            "8",
            "-H",
            "User-Agent: asciiwall-updater",
            "-H",
            "Accept: application/vnd.github+json",
            RELEASES_API,
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("could not run curl.exe: {e}"))?;

    if !out.status.success() {
        return Err("could not reach GitHub releases".into());
    }
    let body = String::from_utf8_lossy(&out.stdout);
    let tag = extract_json_string(&body, "tag_name")
        .ok_or_else(|| "missing tag_name in release response".to_string())?;

    if !is_newer(&tag, CURRENT_VERSION) {
        return Ok(None);
    }

    // Prefer direct exe replacement (instant, silent); fall back to Setup installer.
    if let Some(url) = find_asset_url(&body, "asciiwall.exe") {
        return Ok(Some(UpdateInfo {
            version: tag,
            download_url: url,
            is_setup: false,
        }));
    }
    if let Some(url) = find_asset_url(&body, "asciiwall-Setup.exe") {
        return Ok(Some(UpdateInfo {
            version: tag,
            download_url: url,
            is_setup: true,
        }));
    }
    Err(format!("release {tag} has no Windows binary asset"))
}

/// Downloads the update binary to `%TEMP%`, verifies it is a valid PE executable (`MZ`),
/// and schedules a detached swap-and-relaunch helper so the caller can exit cleanly.
pub fn download_and_launch_update(info: &UpdateInfo) -> Result<(), String> {
    let fname = if info.is_setup {
        "asciiwall_setup_update.exe"
    } else {
        "asciiwall_update.exe"
    };
    let tmp_path: PathBuf = std::env::temp_dir().join(fname);
    let _ = std::fs::remove_file(&tmp_path);

    let status = Command::new("curl.exe")
        .args([
            "-fsSL",
            "--max-time",
            "120",
            "-H",
            "User-Agent: asciiwall-updater",
            "-o",
        ])
        .arg(&tmp_path)
        .arg(&info.download_url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map_err(|e| format!("download failed: {e}"))?;

    if !status.success() || !tmp_path.is_file() {
        let _ = std::fs::remove_file(&tmp_path);
        return Err("failed to download update from GitHub".into());
    }

    let bytes = std::fs::read(&tmp_path).map_err(|e| e.to_string())?;
    if bytes.len() < 100_000 || bytes.get(0..2) != Some(b"MZ") {
        let _ = std::fs::remove_file(&tmp_path);
        return Err("downloaded update file appears invalid".into());
    }

    if info.is_setup {
        Command::new(&tmp_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("failed to launch installer: {e}"))?;
    } else {
        let cur_exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let script = format!(
            "timeout /t 2 /nobreak >nul & copy /Y \"{}\" \"{}\" >nul & del /Q \"{}\" >nul & start \"\" \"{}\"",
            tmp_path.to_string_lossy(),
            cur_exe.to_string_lossy(),
            tmp_path.to_string_lossy(),
            cur_exe.to_string_lossy()
        );
        Command::new("cmd.exe")
            .args(["/C", &script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("failed to launch updater helper: {e}"))?;
    }
    Ok(())
}
