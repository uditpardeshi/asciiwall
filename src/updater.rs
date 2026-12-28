//! Zero-dependency GitHub release update checker and self-updater using Windows built-in curl.exe.
//! Checks the public `/releases/latest` HTTP redirect first so it avoids GitHub REST API 403 rate limits.

use std::fs::OpenOptions;
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const RELEASES_PAGE: &str = "https://github.com/uditpardeshi/asciiwall/releases/latest";
const RELEASES_BASE_DL: &str = "https://github.com/uditpardeshi/asciiwall/releases/download";
const RELEASES_API: &str = "https://api.github.com/repos/uditpardeshi/asciiwall/releases/latest";
const MAX_LOG_BYTES: u64 = 256 * 1024;
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone)]
pub struct UpdateInfo {
    pub version: String,
    pub download_url: String,
    pub is_setup: bool,
}

fn updater_log_path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join("asciiwall");
    let _ = std::fs::create_dir_all(&dir);
    dir.join("updater.log")
}

fn log_update(msg: &str) {
    let path = updater_log_path();
    if let Ok(meta) = std::fs::metadata(&path) {
        if meta.len() > MAX_LOG_BYTES {
            let old = path.with_extension("log.old");
            let _ = std::fs::remove_file(&old);
            let _ = std::fs::rename(&path, &old);
        }
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{msg}");
    }
}

fn curl_path() -> PathBuf {
    if let Some(root) = std::env::var_os("SystemRoot") {
        let sys_curl = PathBuf::from(root).join("System32").join("curl.exe");
        if sys_curl.is_file() {
            return sys_curl;
        }
    }
    PathBuf::from("curl.exe")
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
    let needle = "\"browser_download_url\"";
    let mut search = json;
    while let Some(pos) = search.find(needle) {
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

fn probe_latest_tag_redirect() -> Result<String, String> {
    let out = Command::new(curl_path())
        .args([
            "-sSL",
            "-o",
            "NUL",
            "-w",
            "%{url_effective}",
            "--max-time",
            "10",
            "-H",
            "User-Agent: asciiwall-updater",
            RELEASES_PAGE,
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("could not run curl.exe: {e}"))?;

    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() {
            "redirect check failed".into()
        } else {
            err
        });
    }
    let effective = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let tag = effective
        .rsplit("/tag/")
        .next()
        .map(|s| s.trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty() && !s.contains("http"))
        .ok_or_else(|| format!("unexpected release URL: {effective}"))?;
    Ok(tag)
}

fn url_exists(url: &str) -> bool {
    Command::new(curl_path())
        .args([
            "-fsIL",
            "--max-time",
            "8",
            "-H",
            "User-Agent: asciiwall-updater",
            url,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .is_ok_and(|s| s.success())
}

/// Checks GitHub Releases without hitting unauthenticated REST API rate limits first,
/// falling back to the REST API only if the redirect check fails.
pub fn check_for_update() -> Result<Option<UpdateInfo>, String> {
    if let Ok(tag) = probe_latest_tag_redirect() {
        log_update(&format!("check ok (redirect): current=v{CURRENT_VERSION} latest={tag}"));
        if !is_newer(&tag, CURRENT_VERSION) {
            return Ok(None);
        }
        let exe_url = format!("{RELEASES_BASE_DL}/{tag}/asciiwall.exe");
        if url_exists(&exe_url) {
            return Ok(Some(UpdateInfo {
                version: tag,
                download_url: exe_url,
                is_setup: false,
            }));
        }
        let setup_url = format!("{RELEASES_BASE_DL}/{tag}/asciiwall-setup.exe");
        if url_exists(&setup_url) {
            return Ok(Some(UpdateInfo {
                version: tag,
                download_url: setup_url,
                is_setup: true,
            }));
        }
        let setup_cap = format!("{RELEASES_BASE_DL}/{tag}/asciiwall-Setup.exe");
        if url_exists(&setup_cap) {
            return Ok(Some(UpdateInfo {
                version: tag,
                download_url: setup_cap,
                is_setup: true,
            }));
        }
        return Err(format!("release {tag} has no Windows binary asset"));
    }

    let out = Command::new(curl_path())
        .args([
            "-fsSL",
            "--max-time",
            "10",
            "-H",
            "User-Agent: asciiwall-updater",
            "-H",
            "Accept: application/vnd.github+json",
            RELEASES_API,
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("could not run curl.exe: {e}"))?;

    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        log_update(&format!("check failed: status={} err={}", out.status, err));
        return Err(if err.is_empty() {
            "could not reach GitHub releases".into()
        } else {
            format!("GitHub check failed: {err}")
        });
    }

    let body = String::from_utf8_lossy(&out.stdout);
    let tag = extract_json_string(&body, "tag_name")
        .ok_or_else(|| "missing tag_name in release response".to_string())?;
    log_update(&format!("check ok (api): current=v{CURRENT_VERSION} latest={tag}"));

    if !is_newer(&tag, CURRENT_VERSION) {
        return Ok(None);
    }

    if let Some(url) = find_asset_url(&body, "asciiwall.exe") {
        return Ok(Some(UpdateInfo {
            version: tag,
            download_url: url,
            is_setup: false,
        }));
    }
    if let Some(url) = find_asset_url(&body, "asciiwall-setup.exe") {
        return Ok(Some(UpdateInfo {
            version: tag,
            download_url: url,
            is_setup: true,
        }));
    }
    Err(format!("release {tag} has no Windows binary asset"))
}

/// Downloads the update binary to `%TEMP%`, verifies its PE executable (`MZ`) header,
/// and runs a real `.cmd` helper with retry-copy + logging.
pub fn download_and_launch_update(info: &UpdateInfo) -> Result<(), String> {
    let fname = if info.is_setup {
        "asciiwall_setup_update.exe"
    } else {
        "asciiwall_update.exe"
    };
    let tmp_path: PathBuf = std::env::temp_dir().join(fname);
    let _ = std::fs::remove_file(&tmp_path);

    log_update(&format!("downloading {} -> {}", info.download_url, tmp_path.display()));
    let out = Command::new(curl_path())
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
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("download failed: {e}"))?;

    if !out.status.success() || !tmp_path.is_file() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let _ = std::fs::remove_file(&tmp_path);
        log_update(&format!("download failed: status={} err={}", out.status, err));
        return Err(if err.is_empty() {
            "failed to download update from GitHub".into()
        } else {
            format!("download failed: {err}")
        });
    }

    let bytes = std::fs::read(&tmp_path).map_err(|e| e.to_string())?;
    if bytes.len() < 100_000 || bytes.get(0..2) != Some(b"MZ") {
        let _ = std::fs::remove_file(&tmp_path);
        log_update(&format!("invalid downloaded file: len={}", bytes.len()));
        return Err("downloaded update file appears invalid".into());
    }
    log_update(&format!("download verified: {} bytes (MZ header ok)", bytes.len()));

    if info.is_setup {
        Command::new(&tmp_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("failed to launch installer: {e}"))?;
        return Ok(());
    }

    let cur_exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let log_file = updater_log_path();
    let bat_path = std::env::temp_dir().join("asciiwall_apply_update.cmd");

    let bat = format!(
        "@echo off\r\n\
         setlocal\r\n\
         set \"SRC={src}\"\r\n\
         set \"DST={dst}\"\r\n\
         set \"LOG={log}\"\r\n\
         echo [helper] waiting for old process to exit >> \"%LOG%\"\r\n\
         set /a TRIES=0\r\n\
         :RETRY\r\n\
         ping -n 2 127.0.0.1 >nul\r\n\
         copy /Y \"%SRC%\" \"%DST%\" >nul 2>>\"%LOG%\"\r\n\
         if not errorlevel 1 goto OK\r\n\
         set /a TRIES+=1\r\n\
         if %TRIES% LSS 15 goto RETRY\r\n\
         echo [helper] FAILED to replace \"%DST%\" after %TRIES% tries >> \"%LOG%\"\r\n\
         exit /b 1\r\n\
         :OK\r\n\
         echo [helper] replaced \"%DST%\" on try %TRIES%, relaunching >> \"%LOG%\"\r\n\
         del /Q \"%SRC%\" >nul 2>&1\r\n\
         start \"\" \"%DST%\"\r\n\
         (goto) 2>nul & del \"%~f0\"\r\n",
        src = tmp_path.to_string_lossy(),
        dst = cur_exe.to_string_lossy(),
        log = log_file.to_string_lossy(),
    );
    std::fs::write(&bat_path, bat).map_err(|e| format!("failed to write updater script: {e}"))?;

    let raw = format!("/C \"{}\"", bat_path.to_string_lossy());
    Command::new("cmd.exe")
        .raw_arg(&raw)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("failed to launch updater helper: {e}"))?;

    log_update(&format!("spawned helper: {}", bat_path.display()));
    Ok(())
}
