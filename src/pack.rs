//! .asc format:
//!   "ASC1": cols u16, rows u16, fps u16, frames u32,
//!           per frame: length u32 + LZ4(u8 ramp index XOR previous).
//!   "ASC2": cols u16, rows u16, fps u16, frames u32,
//!           per frame: length u32 + LZ4(u16 packed [ch:4 | r:4 | g:4 | b:4] XOR previous).

use std::io::{Read, Seek, SeekFrom, Write};
use std::process::{Command, Stdio};

pub const RAMP10: &str = " .:-=+*#%@";
pub const RAMP16: &str = " .'`^\",:;!i+*#%@";

pub type Error = Box<dyn std::error::Error>;

#[cfg_attr(not(windows), allow(dead_code))]
pub struct Movie {
    pub cols: u16,
    pub rows: u16,
    pub fps: u16,
    pub is_color: bool,
    pub frames: Vec<Vec<u8>>, // compressed deltas
}

fn find_ffmpeg() -> std::path::PathBuf {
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

pub fn pack(input: &str, output: &str, cols: u16, rows: u16, fps: u16) -> Result<(), Error> {
    // Center-crop directly to 16:9 and scale straight to the target grid (skips 1080p intermediate).
    let filter = format!(
        "fps={fps},crop='min(iw,ih*16/9)':'min(ih,iw*9/16)',\
         scale={cols}:{rows}:flags=bicubic,format=rgb24"
    );
    let mut cmd = Command::new(find_ffmpeg());
    cmd.args([
        "-v",
        "error",
        "-threads",
        "0",
        "-i",
        input,
        "-vf",
        &filter,
        "-f",
        "rawvideo",
        "-",
    ])
    .stdout(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut ffmpeg = cmd
        .spawn()
        .map_err(|e| format!("cannot run ffmpeg (is ffmpeg installed and on PATH?): {e}"))?;
    let mut pipe = std::io::BufReader::with_capacity(
        256 * 1024,
        ffmpeg.stdout.take().ok_or("no ffmpeg output")?,
    );

    let mut out = std::io::BufWriter::with_capacity(256 * 1024, std::fs::File::create(output)?);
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
        for i in 0..cells {
            let x = i % cols_u;
            let y = i / cols_u;
            let dither = BAYER[y & 1][x & 1];
            let r = raw[i * 3];
            let g = raw[i * 3 + 1];
            let b = raw[i * 3 + 2];
            let luma = (77 * r as usize + 150 * g as usize + 29 * b as usize) >> 8;
            let ch = ((luma * ramp_len) >> 8).min(ramp_len - 1) as u16;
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
    }
    if !ffmpeg.wait()?.success() || count == 0 {
        return Err("ffmpeg failed or video has no frames".into());
    }
    out.seek(SeekFrom::Start(10))?;
    out.write_all(&count.to_le_bytes())?;
    out.flush()?;
    println!("{output}: {count} frames, {cols}x{rows} @ {fps} fps (color 3D)");
    Ok(())
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn load(path: &str) -> Result<Movie, Error> {
    let data = std::fs::read(path)?;
    let bad = || Error::from("not a valid .asc file");
    if data.len() < 14 {
        return Err(bad());
    }
    let is_color = match &data[..4] {
        b"ASC1" => false,
        b"ASC2" => true,
        _ => return Err(bad()),
    };
    let u16_at = |i: usize| u16::from_le_bytes([data[i], data[i + 1]]);
    let (cols, rows, fps) = (u16_at(4), u16_at(6), u16_at(8));
    let count = u32::from_le_bytes(data[10..14].try_into()?);
    if cols == 0 || rows == 0 || fps == 0 || count == 0 {
        return Err(bad());
    }
    let mut frames = Vec::new();
    let mut pos = 14;
    for _ in 0..count {
        let len = data.get(pos..pos + 4).ok_or_else(bad)?;
        let len = u32::from_le_bytes(len.try_into()?) as usize;
        pos += 4;
        frames.push(data.get(pos..pos + len).ok_or_else(bad)?.to_vec());
        pos += len;
    }
    Ok(Movie { cols, rows, fps, is_color, frames })
}
