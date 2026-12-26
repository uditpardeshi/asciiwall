//! .asc format: "ASC1", cols u16, rows u16, fps u16, frames u32,
//! then per frame: length u32 + LZ4(frame XOR previous frame).
//! A frame is one byte per cell: an index into the character ramp.

use std::io::{Read, Seek, SeekFrom, Write};
use std::process::{Command, Stdio};

pub const RAMP: &str = " .:-=+*#%@";

pub type Error = Box<dyn std::error::Error>;

#[cfg_attr(not(windows), allow(dead_code))]
pub struct Movie {
    pub cols: u16,
    pub rows: u16,
    pub fps: u16,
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
    // Scale to fill, then center-crop. Cells are about twice as tall as wide,
    // so crop in 16:9 pixel space before squashing to the cell grid.
    let filter = format!(
        "fps={fps},scale=1920:1080:force_original_aspect_ratio=increase,crop=1920:1080,\
         scale={cols}:{rows}:flags=area,format=gray"
    );
    let mut cmd = Command::new(find_ffmpeg());
    cmd.args(["-v", "error", "-i", input, "-vf", &filter, "-f", "rawvideo", "-"])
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
    let mut pipe = ffmpeg.stdout.take().ok_or("no ffmpeg output")?;

    let mut out = std::io::BufWriter::new(std::fs::File::create(output)?);
    out.write_all(b"ASC1")?;
    for v in [cols, rows, fps] {
        out.write_all(&v.to_le_bytes())?;
    }
    out.write_all(&0u32.to_le_bytes())?; // frame count, patched below

    let size = cols as usize * rows as usize;
    let mut raw = vec![0u8; size];
    let mut prev = vec![0u8; size];
    let mut count = 0u32;
    while pipe.read_exact(&mut raw).is_ok() {
        let mut delta = vec![0u8; size];
        for i in 0..size {
            let ch = (raw[i] as usize * RAMP.len() / 256) as u8;
            delta[i] = ch ^ prev[i];
            prev[i] = ch;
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
    println!("{output}: {count} frames, {cols}x{rows} @ {fps} fps");
    Ok(())
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn load(path: &str) -> Result<Movie, Error> {
    let data = std::fs::read(path)?;
    let bad = || Error::from("not a valid .asc file");
    if data.len() < 14 || &data[..4] != b"ASC1" {
        return Err(bad());
    }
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
    Ok(Movie { cols, rows, fps, frames })
}
