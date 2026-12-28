//! .asc format:
//!   "ASC1": cols u16, rows u16, fps u16, frames u32,
//!           per frame: length u32 + LZ4(u8 ramp index XOR previous).
//!   "ASC2": cols u16, rows u16, fps u16, frames u32,
//!           per frame: length u32 + LZ4(u16 packed [ch:4 | r:4 | g:4 | b:4] XOR previous).

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

pub const RAMP10: &str = " .:-=+*#%@";
pub const RAMP16: &str = " .'`^\",:;!i+*#%@";
pub const EDGE4: &str = "|-/\\";

pub type Error = Box<dyn std::error::Error>;

#[cfg_attr(not(windows), allow(dead_code))]
pub struct AscStream {
    pub cols: u16,
    pub rows: u16,
    pub fps: u16,
    pub frame_count: u32,
    pub is_color: bool,
    reader: BufReader<File>,
    comp_buf: Vec<u8>,
}

impl AscStream {
    pub fn open(path: &str) -> Result<Self, Error> {
        let mut reader = BufReader::with_capacity(64 * 1024, File::open(path)?);
        let mut hdr = [0u8; 14];
        reader.read_exact(&mut hdr)?;
        let is_color = match &hdr[..4] {
            b"ASC1" => false,
            b"ASC2" => true,
            _ => return Err("not a valid .asc file".into()),
        };
        let cols = u16::from_le_bytes([hdr[4], hdr[5]]);
        let rows = u16::from_le_bytes([hdr[6], hdr[7]]);
        let fps = u16::from_le_bytes([hdr[8], hdr[9]]);
        let frame_count = u32::from_le_bytes([hdr[10], hdr[11], hdr[12], hdr[13]]);
        if cols == 0 || rows == 0 || fps == 0 || frame_count == 0 {
            return Err("not a valid .asc file".into());
        }
        Ok(Self {
            cols,
            rows,
            fps,
            frame_count,
            is_color,
            reader,
            comp_buf: Vec::new(),
        })
    }

    pub fn rewind(&mut self) -> Result<(), Error> {
        self.reader.seek(SeekFrom::Start(14))?;
        Ok(())
    }

    pub fn read_next_delta(&mut self, delta_out: &mut [u8]) -> Result<(), Error> {
        let mut len_bytes = [0u8; 4];
        self.reader.read_exact(&mut len_bytes)?;
        let len = u32::from_le_bytes(len_bytes) as usize;
        if len > 16 * 1024 * 1024 {
            return Err("corrupt frame length".into());
        }
        self.comp_buf.resize(len, 0);
        self.reader.read_exact(&mut self.comp_buf)?;
        let written = lz4_flex::decompress_into(&self.comp_buf, delta_out)?;
        if written != delta_out.len() {
            return Err("corrupt frame".into());
        }
        Ok(())
    }
}

pub fn find_ffmpeg() -> std::path::PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let local = dir.join("ffmpeg.exe");
            if local.is_file() {
                return local;
            }
        }
    }
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        let docs = std::path::PathBuf::from(profile).join("Documents").join("ffmpeg");
        for candidate in [docs.join("bin").join("ffmpeg.exe"), docs.join("ffmpeg.exe")] {
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    std::path::PathBuf::from("ffmpeg")
}

/// Returns true when a usable `ffmpeg.exe` binary is found locally, in Documents, or on PATH.
pub fn ffmpeg_available() -> bool {
    let p = find_ffmpeg();
    if p.is_file() {
        return true;
    }
    let mut cmd = Command::new(&p);
    cmd.arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    cmd.status().is_ok_and(|s| s.success())
}

pub fn pack(input: &str, output: &str, cols: u16, rows: u16, fps: u16) -> Result<(), Error> {
    let never = AtomicBool::new(false);
    pack_with_progress(input, output, cols, rows, fps, &never, |_| {})
}

pub fn pack_with_progress<F: FnMut(u32)>(
    input: &str,
    output: &str,
    cols: u16,
    rows: u16,
    fps: u16,
    cancel: &AtomicBool,
    mut on_frame: F,
) -> Result<(), Error> {
    let filter = format!(
        "fps={fps},crop='min(iw,ih*16/9)':'min(ih,iw*9/16)',\
         scale={cols}:{rows}:flags=lanczos,format=rgb24"
    );
    let mut cmd = Command::new(find_ffmpeg());
    cmd.args([
        "-v",
        "error",
        "-threads",
        "2",
        "-i",
        input,
        "-vf",
        &filter,
        "-f",
        "rawvideo",
        "-",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
        cmd.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
    }
    let mut ffmpeg = cmd.spawn().map_err(|e| {
        format!("ffmpeg.exe not found ({e}). Keep ffmpeg.exe beside asciiwall.exe to convert videos to ASCII.")
    })?;
    let mut pipe = BufReader::with_capacity(
        256 * 1024,
        ffmpeg.stdout.take().ok_or("no ffmpeg output")?,
    );
    let stderr_handle = ffmpeg.stderr.take();

    let tmp_out = format!("{output}.part");
    let mut out = std::io::BufWriter::with_capacity(256 * 1024, File::create(&tmp_out)?);
    out.write_all(b"ASC2")?;
    for v in [cols, rows, fps] {
        out.write_all(&v.to_le_bytes())?;
    }
    out.write_all(&0u32.to_le_bytes())?; // frame count, patched below

    let cells = cols as usize * rows as usize;
    let mut raw = vec![0u8; cells * 3];
    let mut prev = vec![0u16; cells];
    let mut delta = vec![0u8; cells * 2];
    let mut count = 0u32;
    let ramp_len = RAMP16.len();
    let cols_u = cols as usize;
    const BAYER: [[i16; 2]; 2] = [[-6, 2], [6, -2]];

    while pipe.read_exact(&mut raw).is_ok() {
        if cancel.load(Ordering::Relaxed) {
            let _ = ffmpeg.kill();
            let _ = ffmpeg.wait();
            drop(out);
            let _ = std::fs::remove_file(&tmp_out);
            return Err("cancelled".into());
        }
        for i in 0..cells {
            let x = i % cols_u;
            let y = i / cols_u;
            let dither = BAYER[y & 1][x & 1];
            let r = raw[i * 3];
            let g = raw[i * 3 + 1];
            let b = raw[i * 3 + 2];
            let luma = (77 * r as usize + 150 * g as usize + 29 * b as usize) >> 8;
            let boosted = ((luma * 290) >> 8).min(255);
            let ch = ((boosted * ramp_len) >> 8).min(ramp_len - 1) as u16;
            let r4 = ((r as i16 + dither).clamp(0, 255) >> 4) as u16;
            let g4 = ((g as i16 + dither).clamp(0, 255) >> 4) as u16;
            let b4 = ((b as i16 + dither).clamp(0, 255) >> 4) as u16;
            let packed_cell = ch | (r4 << 4) | (g4 << 8) | (b4 << 12);
            let d = packed_cell ^ prev[i];
            prev[i] = packed_cell;
            let bytes = d.to_le_bytes();
            delta[i * 2] = bytes[0];
            delta[i * 2 + 1] = bytes[1];
        }
        let packed = lz4_flex::compress(&delta);
        out.write_all(&(packed.len() as u32).to_le_bytes())?;
        out.write_all(&packed)?;
        count += 1;
        if count % 10 == 0 {
            on_frame(count);
        }
    }

    let status = ffmpeg.wait()?;
    let mut err_text = String::new();
    if let Some(mut se) = stderr_handle {
        let mut buf = [0u8; 512];
        if let Ok(n) = se.read(&mut buf) {
            err_text = String::from_utf8_lossy(&buf[..n]).trim().to_string();
        }
    }
    if !status.success() || count == 0 {
        drop(out);
        let _ = std::fs::remove_file(&tmp_out);
        if !err_text.is_empty() {
            return Err(format!("ffmpeg error: {err_text}").into());
        }
        return Err("ffmpeg failed or video has no frames".into());
    }
    out.seek(SeekFrom::Start(10))?;
    out.write_all(&count.to_le_bytes())?;
    out.flush()?;
    drop(out);
    if std::path::Path::new(output).exists() {
        let _ = std::fs::remove_file(output);
    }
    std::fs::rename(&tmp_out, output)?;
    println!("{output}: {count} frames, {cols}x{rows} @ {fps} fps (color 3D)");
    Ok(())
}
