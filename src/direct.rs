//! Phase 1: Direct Mode — Still images via Windows Wallpaper API (zero background process),
//! and Original video/GIF playback via Windows Media Foundation + D3D11 hardware decoding.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::core::{s, Interface, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::config::{
    prune_screen_cache, screen_opt_cache_for, AppConfig, LiveOptions, VideoProfile,
    DEFAULT_SCREEN_CACHE_LIMIT_BYTES,
};
use crate::pack::{ffmpeg_available, find_ffmpeg, Error, RAMP16};
use crate::desktop::{
    attach_desktop_window, desktop_icons_visible, primary_monitor_rect,
    refresh_desktop_after_destroy, BackdropCache,
};
use crate::play::{
    compile_cached, glyph_atlas, is_device_lost, log_line, set_active_path, should_pause,
    PausePolicy, PlayHandle, SelectionTracker, ANIM_DURATION_SECS, PATH_HW_NV12, PATH_IDLE,
    PATH_RGB32, PATH_STILL, PATH_SW_NV12,
};

pub fn is_gif(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("gif"))
}

/// Returns the primary monitor's full physical resolution rounded down to multiples of 16
/// (prevents H.264 green padding strip).
pub fn monitor_aligned_size() -> (u32, u32) {
    unsafe {
        let mon = primary_monitor_rect();
        let sw = (mon.right - mon.left).max(640) as u32;
        let sh = (mon.bottom - mon.top).max(360) as u32;
        ((sw & !15).max(640), (sh & !15).max(368))
    }
}

/// Reads encoded video metadata quickly via Media Foundation without decoding frames.
pub fn probe_media_info(path: &Path) -> Option<(u32, u32, f64, u64)> {
    let bytes = std::fs::metadata(path).ok().map(|m| m.len()).unwrap_or(0);
    if is_still_image(path) {
        let (w, h) = still_image_dimensions(path)?;
        return Some((w, h, 0.0, bytes));
    }
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let started = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).is_ok();
        let res = (|| -> Option<(u32, u32, f64, u64)> {
            if !started {
                return None;
            }
            let wide: Vec<u16> = path
                .to_string_lossy()
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let reader = MFCreateSourceReaderFromURL(PCWSTR(wide.as_ptr()), None).ok()?;
            let mt = reader
                .GetNativeMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, 0)
                .ok()?;
            let sz = mt.GetUINT64(&MF_MT_FRAME_SIZE).ok()?;
            let (w, h) = ((sz >> 32) as u32, (sz & 0xFFFF_FFFF) as u32);
            let fps_p = mt.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or((30 << 32) | 1);
            let num = (fps_p >> 32) as f64;
            let den = (fps_p & 0xFFFF_FFFF).max(1) as f64;
            let fps = (num / den).clamp(1.0, 240.0);
            if w > 0 && h > 0 { Some((w, h, fps, bytes)) } else { None }
        })();
        if started {
            let _ = MFShutdown();
        }
        CoUninitialize();
        res
    }
}

/// Reads encoded video dimensions quickly via Media Foundation without decoding frames.
pub fn video_dimensions(path: &Path) -> Option<(u32, u32)> {
    probe_media_info(path).map(|(w, h, _, _)| (w, h))
}

/// Extracts one small BGRA preview frame from a video or still image for the UI detail card.
pub fn thumbnail_bgra(path: &Path, max_w: u32, max_h: u32) -> Option<(u32, u32, Vec<u8>)> {
    if is_still_image(path) {
        return unsafe { decode_still_bgra(path, max_w, max_h) };
    }
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let started = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).is_ok();
        let res = (|| -> Option<(u32, u32, Vec<u8>)> {
            if !started {
                return None;
            }
            let wide: Vec<u16> = path
                .to_string_lossy()
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let mut attrs: Option<IMFAttributes> = None;
            let _ = MFCreateAttributes(&mut attrs, 1);
            if let Some(ref a) = attrs {
                let _ = a.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1);
            }
            let reader = MFCreateSourceReaderFromURL(PCWSTR(wide.as_ptr()), attrs.as_ref()).ok()?;
            let v_stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
            let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
            reader.SetStreamSelection(v_stream, true).ok()?;

            let native = reader.GetNativeMediaType(v_stream, 0).ok()?;
            let sz = native.GetUINT64(&MF_MT_FRAME_SIZE).ok()?;
            let (sw, sh) = ((sz >> 32) as u32, (sz & 0xFFFF_FFFF) as u32);
            if sw == 0 || sh == 0 {
                return None;
            }
            let scale = (max_w as f64 / sw as f64).min(max_h as f64 / sh as f64).min(1.0);
            let tw = ((sw as f64 * scale).round() as u32).max(16) & !1;
            let th = ((sh as f64 * scale).round() as u32).max(16) & !1;
            let mt = MFCreateMediaType().ok()?;
            let _ = mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video);
            let _ = mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32);
            let _ = mt.SetUINT64(&MF_MT_FRAME_SIZE, ((tw as u64) << 32) | (th as u64));
            reader.SetCurrentMediaType(v_stream, None, &mt).ok()?;

            // Seek slightly in (0.5s) to avoid blank fade-in intro frames when possible.
            let seek = windows::Win32::System::Com::StructuredStorage::PROPVARIANT::from(5_000_000i64);
            let _ = reader.SetCurrentPosition(&windows::core::GUID::zeroed(), &seek);

            let mut flags = 0u32;
            let mut sample: Option<IMFSample> = None;
            reader.ReadSample(v_stream, 0, None, Some(&mut flags), None, Some(&mut sample)).ok()?;
            let sample = sample?;
            let buf = sample.GetBufferByIndex(0).or_else(|_| sample.ConvertToContiguousBuffer()).ok()?;
            let mut ptr: *mut u8 = std::ptr::null_mut();
            let mut cur_len = 0u32;
            buf.Lock(&mut ptr, None, Some(&mut cur_len)).ok()?;
            let row_bytes = (tw * 4) as usize;
            let need = row_bytes * th as usize;
            let out = if !ptr.is_null() && (cur_len as usize) >= need {
                let mut pixels = vec![0u8; need];
                std::ptr::copy_nonoverlapping(ptr, pixels.as_mut_ptr(), need);
                Some((tw, th, pixels))
            } else {
                None
            };
            let _ = buf.Unlock();
            out
        })();
        if started {
            let _ = MFShutdown();
        }
        CoUninitialize();
        res
    }
}

/// Downscales a video using Windows' built-in Media Foundation `IMFSinkWriter` (H.264),
/// requiring zero external `ffmpeg.exe`. Runs at below-normal thread priority.
unsafe fn build_screen_res_copy_mf(
    src: &Path,
    dst: &Path,
    tmp: &Path,
    target_w: u32,
    target_h: u32,
    cancel: &AtomicBool,
    mut on_tick: impl FnMut(u32),
) -> Result<PathBuf, String> {
    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).map_err(|e| format!("MFStartup failed: {e}"))?;

    let res = (|| -> Result<PathBuf, String> {
        let wide_src: Vec<u16> = src
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let wide_tmp: Vec<u16> = tmp
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();

        let mut r_attrs: Option<IMFAttributes> = None;
        let _ = MFCreateAttributes(&mut r_attrs, 2);
        if let Some(ref a) = r_attrs {
            // ADVANCED_VIDEO_PROCESSING enables the built-in Video Processor MFT for resizing.
            let _ = a.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1);
            let _ = a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);
        }
        let reader = MFCreateSourceReaderFromURL(PCWSTR(wide_src.as_ptr()), r_attrs.as_ref())
            .map_err(|e| format!("MF reader open failed: {e}"))?;
        let v_stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
        let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
        reader
            .SetStreamSelection(v_stream, true)
            .map_err(|e| format!("no video stream: {e}"))?;

        let native = reader
            .GetNativeMediaType(v_stream, 0)
            .map_err(|e| format!("no native media type: {e}"))?;
        let frame_sz = native
            .GetUINT64(&MF_MT_FRAME_SIZE)
            .map_err(|e| format!("no frame size: {e}"))?;
        let (src_w, src_h) = ((frame_sz >> 32) as u32, (frame_sz & 0xFFFF_FFFF) as u32);
        if src_w <= target_w && src_h <= target_h {
            return Ok(src.to_path_buf());
        }

        // Preserve aspect ratio while fitting within monitor bounds, rounded to 16px macroblocks.
        let scale = (target_w as f64 / src_w as f64).min(target_h as f64 / src_h as f64);
        let out_w = (((src_w as f64 * scale).round() as u32) & !15).max(320).min(target_w);
        let out_h = (((src_h as f64 * scale).round() as u32) & !15).max(240).min(target_h);
        let out_sz = ((out_w as u64) << 32) | (out_h as u64);
        let fps_packed = native
            .GetUINT64(&MF_MT_FRAME_RATE)
            .unwrap_or((30u64 << 32) | 1);

        let dec_nv12 = MFCreateMediaType().map_err(|e| e.to_string())?;
        let _ = dec_nv12.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video);
        let _ = dec_nv12.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12);
        let _ = dec_nv12.SetUINT64(&MF_MT_FRAME_SIZE, out_sz);
        if let Err(e_nv12) = reader.SetCurrentMediaType(v_stream, None, &dec_nv12) {
            // Fallback to RGB32 resized output (MF SinkWriter converts RGB32 -> NV12 -> H.264).
            let dec_rgb = MFCreateMediaType().map_err(|e| e.to_string())?;
            let _ = dec_rgb.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video);
            let _ = dec_rgb.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32);
            let _ = dec_rgb.SetUINT64(&MF_MT_FRAME_SIZE, out_sz);
            reader
                .SetCurrentMediaType(v_stream, None, &dec_rgb)
                .map_err(|e| format!("MF downscale setup failed (nv12={e_nv12}, rgb32={e})"))?;
        }
        let cur_in = reader
            .GetCurrentMediaType(v_stream)
            .map_err(|e| format!("MF GetCurrentMediaType failed: {e}"))?;

        let _ = std::fs::remove_file(tmp);
        let mut w_attrs: Option<IMFAttributes> = None;
        let _ = MFCreateAttributes(&mut w_attrs, 2);
        if let Some(ref a) = w_attrs {
            let _ = a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);
            let _ = a.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1);
        }
        let writer = MFCreateSinkWriterFromURL(PCWSTR(wide_tmp.as_ptr()), None, w_attrs.as_ref())
            .map_err(|e| format!("MF sink writer failed: {e}"))?;

        let bitrate = (out_w.saturating_mul(out_h).saturating_mul(2)).clamp(1_500_000, 6_000_000);
        let enc_out = MFCreateMediaType().map_err(|e| e.to_string())?;
        let _ = enc_out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video);
        let _ = enc_out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264);
        let _ = enc_out.SetUINT32(&MF_MT_AVG_BITRATE, bitrate);
        let _ = enc_out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32);
        let _ = enc_out.SetUINT64(&MF_MT_FRAME_SIZE, out_sz);
        let _ = enc_out.SetUINT64(&MF_MT_FRAME_RATE, fps_packed);
        let _ = enc_out.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1);
        let _ = enc_out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Main.0 as u32);

        let stream_idx = writer
            .AddStream(&enc_out)
            .map_err(|e| format!("MF AddStream failed: {e}"))?;
        writer
            .SetInputMediaType(stream_idx, &cur_in, None)
            .map_err(|e| format!("MF SetInputMediaType failed: {e}"))?;
        writer
            .BeginWriting()
            .map_err(|e| format!("MF BeginWriting failed: {e}"))?;

        // Read total duration (100ns units) for accurate progress percentage when available.
        let dur_100ns: i64 = reader
            .GetPresentationAttribute(
                MF_SOURCE_READER_MEDIASOURCE.0 as u32,
                &MF_PD_DURATION,
            )
            .ok()
            .and_then(|pv| pv.Anonymous.Anonymous.Anonymous.hVal.try_into().ok())
            .unwrap_or(0);

        let fps_num = (fps_packed >> 32).max(1) as i64;
        let fps_den = (fps_packed & 0xFFFF_FFFF).max(1) as i64;
        let frame_dur = (10_000_000i64 * fps_den / fps_num).max(1);
        let mut last_ts = 0i64;
        let mut frames = 0u32;

        loop {
            if cancel.load(Ordering::Relaxed) {
                drop(writer);
                drop(reader);
                let _ = std::fs::remove_file(tmp);
                return Err("cancelled".into());
            }
            let mut flags = 0u32;
            let mut ts = 0i64;
            let mut sample: Option<IMFSample> = None;
            reader
                .ReadSample(v_stream, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample))
                .map_err(|e| format!("MF ReadSample failed: {e}"))?;

            if (flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
                break;
            }
            if let Some(sample) = sample {
                if sample.GetSampleTime().is_err() {
                    let _ = sample.SetSampleTime(last_ts);
                    ts = last_ts;
                }
                if sample.GetSampleDuration().is_err() {
                    let _ = sample.SetSampleDuration(frame_dur);
                }
                last_ts = ts.saturating_add(frame_dur);
                writer
                    .WriteSample(stream_idx, &sample)
                    .map_err(|e| format!("MF WriteSample failed: {e}"))?;
                frames = frames.saturating_add(1);
                if frames % 10 == 0 {
                    let pct = if dur_100ns > 0 {
                        ((ts as f64 / dur_100ns as f64) * 90.0).clamp(5.0, 95.0) as u32
                    } else {
                        10 + (frames % 85)
                    };
                    on_tick(pct);
                }
            }
        }

        if frames == 0 {
            drop(writer);
            drop(reader);
            let _ = std::fs::remove_file(tmp);
            return Err("MF encoder produced 0 frames".into());
        }

        writer
            .Finalize()
            .map_err(|e| format!("MF Finalize failed: {e}"))?;
        drop(writer);
        drop(reader);

        let _ = std::fs::remove_file(dst);
        std::fs::rename(tmp, dst).map_err(|e| format!("rename failed: {e}"))?;
        prune_screen_cache(DEFAULT_SCREEN_CACHE_LIMIT_BYTES);
        log_line(&format!(
            "screen_opt mf ok: {} {}x{} -> {}x{} ({} frames)",
            src.display(),
            src_w,
            src_h,
            out_w,
            out_h,
            frames
        ));
        Ok(dst.to_path_buf())
    })();

    let _ = MFShutdown();
    CoUninitialize();
    res
}

/// Builds a cached H.264 copy matching the selected `VideoProfile` bounds.
/// Uses Windows' built-in Media Foundation encoder first (works standalone with zero `ffmpeg.exe`),
/// falling back to `ffmpeg.exe` only when available.
pub fn build_screen_res_copy(
    src: &Path,
    target_w: u32,
    target_h: u32,
    profile: VideoProfile,
    cancel: &AtomicBool,
    mut on_tick: impl FnMut(u32),
) -> Result<PathBuf, String> {
    let dst = screen_opt_cache_for(src, target_w, target_h, profile);
    if dst.is_file() {
        return Ok(dst);
    }
    let tmp = dst.with_extension("tmp.mp4");

    match unsafe { build_screen_res_copy_mf(src, &dst, &tmp, target_w, target_h, cancel, &mut on_tick) } {
        Ok(p) => return Ok(p),
        Err(e) if e == "cancelled" => return Err(e),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            log_line(&format!("screen_opt mf fallback: {e}"));
            if !ffmpeg_available() {
                return Err(format!("Built-in optimizer failed ({e}) and ffmpeg.exe is not installed."));
            }
        }
    }

    let vf = format!(
        "scale={target_w}:{target_h}:force_original_aspect_ratio=increase,crop={target_w}:{target_h}"
    );
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
    let mut cmd = Command::new(find_ffmpeg());
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-threads", "2", "-i"])
        .arg(src)
        .args([
            "-vf", &vf,
            "-c:v", "libx264",
            "-preset", "veryfast",
            "-crf", "19",
            "-pix_fmt", "yuv420p",
            "-refs", "1",
            "-bf", "0",
            "-g", "48",
            "-threads", "2",
            "-an",
            "-movflags", "+faststart",
        ])
        .arg(&tmp)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);

    let mut child = cmd.spawn().map_err(|e| format!("failed to run ffmpeg: {e}"))?;
    let mut tick: u32 = 0;
    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(&tmp);
            return Err("cancelled".into());
        }
        match child.try_wait() {
            Ok(Some(status)) if status.success() && tmp.is_file() => {
                let _ = std::fs::rename(&tmp, &dst);
                return Ok(dst);
            }
            Ok(Some(_)) => {
                let _ = std::fs::remove_file(&tmp);
                return Err("ffmpeg failed to optimize video".into());
            }
            Ok(None) => {
                tick = tick.saturating_add(1);
                on_tick(tick);
                std::thread::sleep(Duration::from_millis(120));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = std::fs::remove_file(&tmp);
                return Err(format!("ffmpeg wait error: {e}"));
            }
        }
    }
}

pub fn is_still_image(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "jpg" | "jpeg" | "png" | "bmp" | "webp" | "tif" | "tiff"
    )
}

pub fn set_still_wallpaper(path: &Path) -> Result<(), String> {
    let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut wide: Vec<u16> = abs
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        SystemParametersInfoW(
            SPI_SETDESKWALLPAPER,
            0,
            Some(wide.as_mut_ptr().cast()),
            SPIF_UPDATEINIFILE | SPIF_SENDCHANGE,
        )
        .map_err(|e| format!("failed to set wallpaper: {e}"))?;
    }
    Ok(())
}

const DIRECT_SHADER: &str = r#"
Texture2D<float>  texY     : register(t0);
Texture2D<float2> texUV    : register(t1);
Texture2D<float4> texBGRA  : register(t2);
Texture2D<float>  texAtlas : register(t3);
SamplerState samLinear : register(s0);
cbuffer C : register(b0) {
    float2 uvScale;
    float2 uvOffset;
    uint is_nv12;
    float brightness;
    float anim_t;
    uint atlas_cols;
    float4 sel_rect;
    float2 screen;
    uint2 atlas_cell;
};

struct VSOut {
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
};

VSOut vs(uint id : SV_VertexID) {
    VSOut o;
    float2 p = float2((id << 1) & 2, id & 2);
    o.pos = float4(p * float2(2, -2) + float2(-1, 1), 0, 1);
    o.uv = p * uvScale + uvOffset;
    return o;
}

float3 sampleMedia(float2 uv) {
    if (is_nv12 == 0) {
        return texBGRA.SampleLevel(samLinear, uv, 0).rgb;
    }
    float y = texY.SampleLevel(samLinear, uv, 0);
    float2 c = texUV.SampleLevel(samLinear, uv, 0) - float2(0.5, 0.5);
    float yc = 1.164383 * max(y - 0.062745, 0.0);
    float r = yc + 1.792741 * c.y;
    float g = yc - 0.213249 * c.x - 0.532909 * c.y;
    float b = yc + 2.112402 * c.x;
    return saturate(float3(r, g, b));
}

float sampleAtlas(uint ch, float2 f) {
    float2 pos = clamp(f, 0.0, 0.999) * float2(atlas_cell - 1);
    uint2 p0 = uint2(floor(pos));
    uint2 p1 = min(p0 + 1, atlas_cell - 1);
    float2 w = frac(pos);
    int xOff = int(ch * atlas_cell.x);
    float a00 = texAtlas.Load(int3(xOff + int(p0.x), int(p0.y), 0));
    float a10 = texAtlas.Load(int3(xOff + int(p1.x), int(p0.y), 0));
    float a01 = texAtlas.Load(int3(xOff + int(p0.x), int(p1.y), 0));
    float a11 = texAtlas.Load(int3(xOff + int(p1.x), int(p1.y), 0));
    return lerp(lerp(a00, a10, w.x), lerp(a01, a11, w.x), w.y);
}

float3 evalAsciiAtCols(float2 pUv, float cols) {
    float aspect = screen.x / max(screen.y, 1.0);
    float2 grid = float2(cols, max(round(cols / aspect / 1.8), 8.0));
    float2 g = pUv * grid;
    float2 f = frac(g);
    float2 cellCenter = (floor(g) + 0.5) / grid;
    float2 mediaUv = cellCenter * uvScale + uvOffset;
    float3 col = sampleMedia(mediaUv);
    float luma = dot(col, float3(0.299, 0.587, 0.114));
    float boosted = saturate(pow(max(luma, 0.0001), 0.86) * 1.15);
    uint maxCh = max(atlas_cols, 1u) - 1u;
    uint ch = min(uint(round(boosted * float(maxCh))), maxCh);
    float a = smoothstep(0.06, 0.80, sampleAtlas(ch, f));
    float3 cleanCol = pow(max(col, 0.0001), 0.88);
    return cleanCol * (a * (0.42 + 0.90 * boosted) * 1.16 + 0.06 * boosted);
}

float4 ps(VSOut i) : SV_Target {
    float3 rgb = sampleMedia(i.uv);
    if (anim_t < 0.999 && atlas_cols > 0u) {
        float morphT = saturate(anim_t / 0.88);
        float eased = morphT < 0.5 ? 2.0 * morphT * morphT : 1.0 - pow(-2.0 * morphT + 2.0, 2.0) * 0.5;
        float level = lerp(log2(34.0), log2(280.0), eased);
        float c0 = exp2(floor(level));
        float c1 = exp2(ceil(level));
        float blend = smoothstep(0.12, 0.88, frac(level));
        float3 asciiCol = lerp(evalAsciiAtCols(i.pos.xy / screen, c0), evalAsciiAtCols(i.pos.xy / screen, c1), blend);
        float dissolve = smoothstep(0.58, 1.0, anim_t);
        rgb = lerp(asciiCol, rgb, dissolve);
    }
    rgb = saturate(rgb * brightness);
    if (sel_rect.z > sel_rect.x && sel_rect.w > sel_rect.y) {
        if (i.pos.x >= sel_rect.x && i.pos.x <= sel_rect.z && i.pos.y >= sel_rect.y && i.pos.y <= sel_rect.w) {
            bool border = (i.pos.x < sel_rect.x + 1.5 || i.pos.x > sel_rect.z - 1.5 ||
                           i.pos.y < sel_rect.y + 1.5 || i.pos.y > sel_rect.w - 1.5);
            float3 selFill = float3(0.04, 0.52, 1.0);
            float3 selBorder = float3(0.25, 0.65, 1.0);
            rgb = border ? lerp(rgb, selBorder, 0.90) : lerp(rgb, selFill, 0.24);
        }
    }
    return float4(rgb, 1.0);
}
"#;

const ANIM_ATLAS_CW: u32 = 24;
const ANIM_ATLAS_CH: u32 = 40;

unsafe fn create_anim_atlas(
    device: &ID3D11Device,
) -> Result<(ID3D11Texture2D, ID3D11ShaderResourceView), Error> {
    let data = glyph_atlas(ANIM_ATLAS_CW as i32, ANIM_ATLAS_CH as i32, RAMP16)?;
    let width = ANIM_ATLAS_CW * RAMP16.len() as u32;
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: ANIM_ATLAS_CH,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_R8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        ..Default::default()
    };
    let init = D3D11_SUBRESOURCE_DATA {
        pSysMem: data.as_ptr().cast(),
        SysMemPitch: width,
        SysMemSlicePitch: 0,
    };
    let mut tex = None;
    device.CreateTexture2D(&desc, Some(&init), Some(&mut tex))?;
    let tex = tex.ok_or("no anim atlas texture")?;
    let mut srv = None;
    device.CreateShaderResourceView(&tex, None, Some(&mut srv))?;
    Ok((tex, srv.ok_or("no anim atlas srv")?))
}

#[repr(C)]
struct GdiplusStartupInput {
    gdiplus_version: u32,
    debug_event_callback: usize,
    suppress_background_thread: i32,
    suppress_external_codecs: i32,
}

#[repr(C)]
struct GpRect {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

#[repr(C)]
struct GpBitmapData {
    width: u32,
    height: u32,
    stride: i32,
    pixel_format: i32,
    scan0: *mut u8,
    reserved: usize,
}

#[link(name = "gdiplus")]
extern "system" {
    fn GdiplusStartup(token: *mut usize, input: *const GdiplusStartupInput, output: *mut std::ffi::c_void) -> i32;
    fn GdiplusShutdown(token: usize);
    fn GdipCreateBitmapFromFile(filename: *const u16, bitmap: *mut *mut std::ffi::c_void) -> i32;
    fn GdipCreateBitmapFromScan0(width: i32, height: i32, stride: i32, format: i32, scan0: *mut u8, bitmap: *mut *mut std::ffi::c_void) -> i32;
    fn GdipGetImageGraphicsContext(image: *mut std::ffi::c_void, graphics: *mut *mut std::ffi::c_void) -> i32;
    fn GdipSetInterpolationMode(graphics: *mut std::ffi::c_void, mode: i32) -> i32;
    fn GdipDrawImageRectI(graphics: *mut std::ffi::c_void, image: *mut std::ffi::c_void, x: i32, y: i32, width: i32, height: i32) -> i32;
    fn GdipDeleteGraphics(graphics: *mut std::ffi::c_void) -> i32;
    fn GdipGetImageWidth(image: *mut std::ffi::c_void, width: *mut u32) -> i32;
    fn GdipGetImageHeight(image: *mut std::ffi::c_void, height: *mut u32) -> i32;
    fn GdipBitmapLockBits(image: *mut std::ffi::c_void, rect: *const GpRect, flags: u32, format: i32, locked: *mut GpBitmapData) -> i32;
    fn GdipBitmapUnlockBits(image: *mut std::ffi::c_void, locked: *mut GpBitmapData) -> i32;
    fn GdipDisposeImage(image: *mut std::ffi::c_void) -> i32;
}

fn still_image_dimensions(path: &Path) -> Option<(u32, u32)> {
    unsafe {
        let mut token: usize = 0;
        let input = GdiplusStartupInput {
            gdiplus_version: 1,
            debug_event_callback: 0,
            suppress_background_thread: 0,
            suppress_external_codecs: 0,
        };
        if GdiplusStartup(&mut token, &input, std::ptr::null_mut()) != 0 {
            return None;
        }
        let res = (|| -> Option<(u32, u32)> {
            let wide: Vec<u16> = path.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
            let mut bmp: *mut std::ffi::c_void = std::ptr::null_mut();
            if GdipCreateBitmapFromFile(wide.as_ptr(), &mut bmp) != 0 || bmp.is_null() {
                return None;
            }
            let (mut w, mut h) = (0u32, 0u32);
            let ok = GdipGetImageWidth(bmp, &mut w) == 0 && GdipGetImageHeight(bmp, &mut h) == 0 && w > 0 && h > 0;
            let _ = GdipDisposeImage(bmp);
            if ok { Some((w, h)) } else { None }
        })();
        GdiplusShutdown(token);
        res
    }
}

/// Decodes a still image into BGRA pixels, downscaling oversized 8K/12K photos to fit `(max_w, max_h)`
/// so reveal animations and UI thumbnails never allocate 150-200 MB raw RGBA buffers.
unsafe fn decode_still_bgra(path: &Path, max_w: u32, max_h: u32) -> Option<(u32, u32, Vec<u8>)> {
    let mut token: usize = 0;
    let input = GdiplusStartupInput {
        gdiplus_version: 1,
        debug_event_callback: 0,
        suppress_background_thread: 0,
        suppress_external_codecs: 0,
    };
    if GdiplusStartup(&mut token, &input, std::ptr::null_mut()) != 0 {
        return None;
    }
    let res = (|| -> Option<(u32, u32, Vec<u8>)> {
        let wide: Vec<u16> = path
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut src_bmp: *mut std::ffi::c_void = std::ptr::null_mut();
        if GdipCreateBitmapFromFile(wide.as_ptr(), &mut src_bmp) != 0 || src_bmp.is_null() {
            return None;
        }
        let (mut sw, mut sh) = (0u32, 0u32);
        let ok = GdipGetImageWidth(src_bmp, &mut sw) == 0 && GdipGetImageHeight(src_bmp, &mut sh) == 0 && sw > 0 && sh > 0;
        let out = if ok {
            let (tw, th, active_bmp, owns_scaled) = if sw > max_w || sh > max_h {
                let scale = (max_w as f64 / sw as f64).min(max_h as f64 / sh as f64);
                let nw = ((sw as f64 * scale).round() as u32).max(16);
                let nh = ((sh as f64 * scale).round() as u32).max(16);
                let mut dst_bmp: *mut std::ffi::c_void = std::ptr::null_mut();
                let mut gfx: *mut std::ffi::c_void = std::ptr::null_mut();
                if GdipCreateBitmapFromScan0(nw as i32, nh as i32, 0, 0x26200A, std::ptr::null_mut(), &mut dst_bmp) == 0
                    && !dst_bmp.is_null()
                    && GdipGetImageGraphicsContext(dst_bmp, &mut gfx) == 0
                    && !gfx.is_null()
                {
                    let _ = GdipSetInterpolationMode(gfx, 7); // HighQualityBicubic
                    let _ = GdipDrawImageRectI(gfx, src_bmp, 0, 0, nw as i32, nh as i32);
                    let _ = GdipDeleteGraphics(gfx);
                    (nw, nh, dst_bmp, true)
                } else {
                    if !dst_bmp.is_null() {
                        let _ = GdipDisposeImage(dst_bmp);
                    }
                    (sw, sh, src_bmp, false)
                }
            } else {
                (sw, sh, src_bmp, false)
            };
            let rect = GpRect { x: 0, y: 0, width: tw as i32, height: th as i32 };
            let mut data = GpBitmapData {
                width: 0,
                height: 0,
                stride: 0,
                pixel_format: 0,
                scan0: std::ptr::null_mut(),
                reserved: 0,
            };
            let locked_out = if GdipBitmapLockBits(active_bmp, &rect, 1, 0x26200A, &mut data) == 0 && !data.scan0.is_null() {
                let row_bytes = (tw * 4) as usize;
                let mut pixels = vec![0u8; row_bytes * th as usize];
                for y in 0..th as usize {
                    let src_row = data.scan0.offset((y as isize) * (data.stride as isize));
                    std::ptr::copy_nonoverlapping(src_row, pixels.as_mut_ptr().add(y * row_bytes), row_bytes);
                }
                let _ = GdipBitmapUnlockBits(active_bmp, &mut data);
                Some((tw, th, pixels))
            } else {
                None
            };
            if owns_scaled {
                let _ = GdipDisposeImage(active_bmp);
            }
            locked_out
        } else {
            None
        };
        let _ = GdipDisposeImage(src_bmp);
        out
    })();
    GdiplusShutdown(token);
    res
}

/// Plays the coarse-to-fine ASCII morph dissolving into a still image, then hands off
/// cleanly to Windows' native wallpaper API (0% CPU/GPU/RAM afterwards).
/// Returns a cancellable `PlayHandle` so rapid wallpaper switches never stack threads.
pub fn spawn_still_reveal(path: std::path::PathBuf, brightness: f32, alpha: u8) -> PlayHandle {
    let stop = Arc::new(AtomicBool::new(false));
    let paused = Arc::new(AtomicBool::new(false));
    let stop_clone = Arc::clone(&stop);
    let thread = std::thread::spawn(move || {
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let (width, height) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
            let cap_w = (width.max(640) as u32).min(1920);
            let cap_h = (height.max(360) as u32).min(1080);
            let Some((img_w, img_h, pixels)) = decode_still_bgra(&path, cap_w, cap_h) else {
                if !stop_clone.load(Ordering::Relaxed) {
                    let _ = set_still_wallpaper(&path);
                    set_active_path(PATH_STILL);
                }
                return;
            };
            if stop_clone.load(Ordering::Relaxed) {
                return;
            }
            let Ok(host) = attach_desktop_window(alpha) else {
                let _ = set_still_wallpaper(&path);
                return;
            };
            let hwnd = host.hwnd;
            let (width, height) = (host.width(), host.height());
            let Ok((swap, device, ctx, target)) = create_d3d_device_and_swap(hwnd, width, height, false) else {
                let _ = DestroyWindow(hwnd);
                let _ = set_still_wallpaper(&path);
                return;
            };
            let tex_desc = D3D11_TEXTURE2D_DESC {
                Width: img_w,
                Height: img_h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                ..Default::default()
            };
            let init = D3D11_SUBRESOURCE_DATA {
                pSysMem: pixels.as_ptr().cast(),
                SysMemPitch: img_w * 4,
                SysMemSlicePitch: 0,
            };
            let mut img_tex = None;
            let mut img_srv = None;
            if device.CreateTexture2D(&tex_desc, Some(&init), Some(&mut img_tex)).is_err() {
                let _ = DestroyWindow(hwnd);
                let _ = set_still_wallpaper(&path);
                return;
            }
            drop(pixels);
            let Some(img_tex) = img_tex else {
                let _ = DestroyWindow(hwnd);
                let _ = set_still_wallpaper(&path);
                return;
            };
            if device.CreateShaderResourceView(&img_tex, None, Some(&mut img_srv)).is_err() {
                let _ = DestroyWindow(hwnd);
                let _ = set_still_wallpaper(&path);
                return;
            }
            let Ok((_atlas_tex, atlas_srv)) = create_anim_atlas(&device) else {
                let _ = DestroyWindow(hwnd);
                let _ = set_still_wallpaper(&path);
                return;
            };
            let Ok((cbuf, mut dconst)) = set_aspect_cbuffer(
                &device, &ctx, img_w, img_h, width, height, false, brightness, 0.0,
            ) else {
                let _ = DestroyWindow(hwnd);
                let _ = set_still_wallpaper(&path);
                return;
            };

            ctx.PSSetShaderResources(2, Some(&[img_srv, Some(atlas_srv)]));
            let start = Instant::now();
            let mut msg = MSG::default();
            let mut native_set = false;
            let mut shown = false;
            loop {
                if stop_clone.load(Ordering::Relaxed) {
                    break;
                }
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&msg);
                }
                let t = (start.elapsed().as_secs_f32() / ANIM_DURATION_SECS).min(1.0);
                dconst.anim_t = t;
                ctx.UpdateSubresource(&cbuf, 0, None, (&dconst as *const DirectConstants).cast(), 0, 0);
                ctx.OMSetRenderTargets(Some(&[target.clone()]), None);
                ctx.Draw(3, 0);
                let _ = swap.Present(0, DXGI_PRESENT(0));
                if !shown {
                    shown = true;
                    host.reveal();
                }
                if t >= 0.85 && !native_set {
                    native_set = true;
                    let _ = set_still_wallpaper(&path);
                    set_active_path(PATH_STILL);
                }
                if t >= 1.0 {
                    std::thread::sleep(Duration::from_millis(120));
                    break;
                }
                std::thread::sleep(Duration::from_millis(33));
            }
            drop(target);
            drop(cbuf);
            drop(img_tex);
            drop(_atlas_tex);
            drop(ctx);
            drop(swap);
            drop(device);
            if IsWindow(Some(hwnd)).as_bool() {
                let _ = DestroyWindow(hwnd);
            }
        }
    });
    PlayHandle { stop, paused, thread: Some(thread) }
}

unsafe fn compile_direct(name: &str, entry: windows::core::PCSTR, target: windows::core::PCSTR) -> Result<Vec<u8>, Error> {
    compile_cached(name, DIRECT_SHADER, entry, target)
}

pub fn play(path: &str) -> Result<(), Error> {
    let stop = Arc::new(AtomicBool::new(false));
    let paused = Arc::new(AtomicBool::new(false));
    let opts = Arc::new(LiveOptions::from_config(&AppConfig::default()));
    let res = unsafe { run_direct(path, opts, false, false, &stop, &paused, None) };
    if let Err(ref e) = res {
        log_line(&format!("direct play error: {e}"));
    }
    res
}

/// Returns `(handle, fell_back_to_rgb32)`.
pub fn spawn(
    path: String,
    opts: Arc<LiveOptions>,
    sw_decode: bool,
    animate: bool,
) -> Result<(PlayHandle, bool), String> {
    let stop = Arc::new(AtomicBool::new(false));
    let paused = Arc::new(AtomicBool::new(false));
    let stop_clone = Arc::clone(&stop);
    let paused_clone = Arc::clone(&paused);
    let (tx, rx) = std::sync::mpsc::sync_channel::<Result<bool, String>>(1);

    let thread = std::thread::spawn(move || {
        let mut ready = Some(tx);
        if let Err(e) = unsafe { run_direct(&path, opts, sw_decode, animate, &stop_clone, &paused_clone, ready.as_mut()) } {
            log_line(&format!("direct run error: {e}"));
            if let Some(tx) = ready.take() {
                let _ = tx.send(Err(e.to_string()));
            }
        }
    });

    match rx.recv() {
        Ok(Ok(rgb32_fallback)) => Ok((PlayHandle { stop, paused, thread: Some(thread) }, rgb32_fallback)),
        Ok(Err(e)) => {
            let _ = thread.join();
            Err(e)
        }
        Err(_) => {
            let _ = thread.join();
            Err("direct wallpaper thread exited unexpectedly".into())
        }
    }
}

unsafe fn create_d3d_device_and_swap(
    hwnd: HWND,
    width: i32,
    height: i32,
    hw_video: bool,
) -> Result<(IDXGISwapChain, ID3D11Device, ID3D11DeviceContext, Option<ID3D11RenderTargetView>), Error> {
    let video_flags = D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT;
    let sw_flags = D3D11_CREATE_DEVICE_SINGLETHREADED;
    let attempts: &[(D3D_DRIVER_TYPE, D3D11_CREATE_DEVICE_FLAG, DXGI_SWAP_EFFECT, u32, bool, &str)] = if hw_video {
        &[
            (D3D_DRIVER_TYPE_HARDWARE, video_flags, DXGI_SWAP_EFFECT_FLIP_DISCARD, 2, true, "hw_vid+flip"),
            (D3D_DRIVER_TYPE_HARDWARE, video_flags, DXGI_SWAP_EFFECT_DISCARD, 1, true, "hw_vid+discard"),
            (D3D_DRIVER_TYPE_HARDWARE, sw_flags, DXGI_SWAP_EFFECT_FLIP_DISCARD, 2, false, "hw+flip"),
            (D3D_DRIVER_TYPE_HARDWARE, sw_flags, DXGI_SWAP_EFFECT_DISCARD, 1, false, "hw+discard"),
            (D3D_DRIVER_TYPE_WARP, sw_flags, DXGI_SWAP_EFFECT_DISCARD, 1, false, "warp+discard"),
        ]
    } else {
        &[
            (D3D_DRIVER_TYPE_HARDWARE, sw_flags, DXGI_SWAP_EFFECT_FLIP_DISCARD, 2, false, "hw+flip"),
            (D3D_DRIVER_TYPE_HARDWARE, sw_flags, DXGI_SWAP_EFFECT_DISCARD, 1, false, "hw+discard"),
            (D3D_DRIVER_TYPE_WARP, sw_flags, DXGI_SWAP_EFFECT_DISCARD, 1, false, "warp+discard"),
        ]
    };
    let (mut swap, mut device, mut ctx) = (None, None, None);
    let mut last_err: Option<windows::core::Error> = None;
    let mut used_video = false;
    let mut chosen = "";
    for &(driver, flags, effect, count, is_vid, label) in attempts {
        let swap_desc = DXGI_SWAP_CHAIN_DESC {
            BufferDesc: DXGI_MODE_DESC {
                Width: width as u32,
                Height: height as u32,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                ..Default::default()
            },
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: count,
            OutputWindow: hwnd,
            Windowed: true.into(),
            SwapEffect: effect,
            Flags: 0,
        };
        swap = None;
        device = None;
        ctx = None;
        match D3D11CreateDeviceAndSwapChain(
            None,
            driver,
            HMODULE::default(),
            flags,
            None,
            D3D11_SDK_VERSION,
            Some(&swap_desc),
            Some(&mut swap),
            Some(&mut device),
            None,
            Some(&mut ctx),
        ) {
            Ok(()) if swap.is_some() && device.is_some() && ctx.is_some() => {
                used_video = is_vid;
                chosen = label;
                break;
            }
            Ok(()) => {}
            Err(e) => {
                log_line(&format!("direct d3d11 attempt {label} failed: {e}"));
                last_err = Some(e);
            }
        }
    }
    let swap = match swap {
        Some(s) => s,
        None => return Err(last_err.map(Into::into).unwrap_or_else(|| "no swap chain".into())),
    };
    let device = device.ok_or("no device")?;
    let ctx = ctx.ok_or("no context")?;
    log_line(&format!("direct d3d11 ready: {chosen} {}x{}", width, height));
    if used_video {
        if let Ok(mt) = device.cast::<ID3D11Multithread>() {
            let _ = mt.SetMultithreadProtected(true);
        }
    }

    let back: ID3D11Texture2D = swap.GetBuffer(0)?;
    let mut target = None;
    device.CreateRenderTargetView(&back, None, Some(&mut target))?;

    let mut vs = None;
    device.CreateVertexShader(&compile_direct("direct_vs", s!("vs"), s!("vs_4_0"))?, None, Some(&mut vs))?;
    let mut ps = None;
    device.CreatePixelShader(&compile_direct("direct_ps", s!("ps"), s!("ps_4_0"))?, None, Some(&mut ps))?;

    let samp_desc = D3D11_SAMPLER_DESC {
        Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
        AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
        AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
        AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
        ComparisonFunc: D3D11_COMPARISON_NEVER,
        MaxLOD: f32::MAX,
        ..Default::default()
    };
    let mut sampler = None;
    device.CreateSamplerState(&samp_desc, Some(&mut sampler))?;

    ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
    ctx.VSSetShader(vs.as_ref(), None);
    ctx.PSSetShader(ps.as_ref(), None);
    ctx.PSSetSamplers(0, Some(&[sampler]));
    ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
        Width: width as f32,
        Height: height as f32,
        MaxDepth: 1.0,
        ..Default::default()
    }]));

    Ok((swap, device, ctx, target))
}

#[repr(C)]
struct DirectConstants {
    uv_scale: [f32; 2],
    uv_offset: [f32; 2],
    is_nv12: u32,
    brightness: f32,
    anim_t: f32,
    atlas_cols: u32,
    sel_rect: [f32; 4],
    screen: [f32; 2],
    atlas_cell: [u32; 2],
}

unsafe fn set_aspect_cbuffer(
    device: &ID3D11Device,
    ctx: &ID3D11DeviceContext,
    vid_w: u32,
    vid_h: u32,
    scr_w: i32,
    scr_h: i32,
    is_nv12: bool,
    brightness: f32,
    anim_t: f32,
) -> Result<(ID3D11Buffer, DirectConstants), Error> {
    let va = (vid_w.max(1) as f32) / (vid_h.max(1) as f32);
    let sa = (scr_w.max(1) as f32) / (scr_h.max(1) as f32);
    let (uv_scale, uv_offset) = if va > sa {
        let sx = sa / va;
        ([sx, 1.0], [(1.0 - sx) * 0.5, 0.0])
    } else {
        let sy = va / sa;
        ([1.0, sy], [0.0, (1.0 - sy) * 0.5])
    };
    let data = DirectConstants {
        uv_scale,
        uv_offset,
        is_nv12: u32::from(is_nv12),
        brightness,
        anim_t,
        atlas_cols: RAMP16.len() as u32,
        sel_rect: [0.0; 4],
        screen: [scr_w.max(1) as f32, scr_h.max(1) as f32],
        atlas_cell: [ANIM_ATLAS_CW, ANIM_ATLAS_CH],
    };
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: size_of::<DirectConstants>() as u32,
        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
        ..Default::default()
    };
    let init = D3D11_SUBRESOURCE_DATA {
        pSysMem: (&data as *const DirectConstants).cast(),
        ..Default::default()
    };
    let mut cbuf = None;
    device.CreateBuffer(&desc, Some(&init), Some(&mut cbuf))?;
    let cbuf = cbuf.ok_or("no cbuf")?;
    ctx.VSSetConstantBuffers(0, Some(&[Some(cbuf.clone())]));
    ctx.PSSetConstantBuffers(0, Some(&[Some(cbuf.clone())]));
    Ok((cbuf, data))
}

unsafe fn open_mf_reader(
    path: &str,
    device: &ID3D11Device,
    hw_video: bool,
) -> Result<(IMFSourceReader, u32, u32, f64, bool, bool), String> {
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();

    // Try hardware D3D11 decoding with NV12 + MF_LOW_LATENCY when Low-RAM mode is off.
    if hw_video {
        let mut token = 0u32;
        let mut manager: Option<IMFDXGIDeviceManager> = None;
        if MFCreateDXGIDeviceManager(&mut token, &mut manager).is_ok() {
            if let Some(manager) = manager {
                if manager.ResetDevice(device, token).is_ok() {
                    let mut attrs: Option<IMFAttributes> = None;
                    if MFCreateAttributes(&mut attrs, 3).is_ok() {
                        if let Some(attrs) = attrs {
                            let _ = attrs.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &manager);
                            let _ = attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);
                            let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
                            if let Ok(reader) = MFCreateSourceReaderFromURL(PCWSTR(wide.as_ptr()), &attrs) {
                                let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
                                if reader.SetStreamSelection(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, true).is_ok() {
                                    if let Ok(out_type) = MFCreateMediaType() {
                                        let _ = out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video);
                                        let _ = out_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12);
                                        if reader.SetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, None, &out_type).is_ok() {
                                            // Ask HW decoder to keep worker threads minimal where supported.
                                            let mut codec_api: *mut std::ffi::c_void = std::ptr::null_mut();
                                            if reader
                                                .GetServiceForStream(
                                                    MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                                                    &windows::core::GUID::zeroed(),
                                                    &ICodecAPI::IID,
                                                    &mut codec_api,
                                                )
                                                .is_ok()
                                                && !codec_api.is_null()
                                            {
                                                let api = ICodecAPI::from_raw(codec_api);
                                                let v1 = VARIANT::from(1u32);
                                                let _ = api.SetValue(&CODECAPI_AVDecNumWorkerThreads, &v1);
                                            }
                                            let (r, w, h, f, nv12) = read_stream_meta(&reader, true)?;
                                            return Ok((r, w, h, f, nv12, true));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // Software NV12 path (no DXVA / no igd11dxva64 GPU pool, uploaded via 2 tiny textures).
    let mut attrs: Option<IMFAttributes> = None;
    let _ = MFCreateAttributes(&mut attrs, 2);
    if let Some(ref a) = attrs {
        let _ = a.SetUINT32(&MF_LOW_LATENCY, 1);
        let _ = a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 0);
    }
    if let Ok(reader) = MFCreateSourceReaderFromURL(PCWSTR(wide.as_ptr()), attrs.as_ref()) {
        let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
        if reader.SetStreamSelection(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, true).is_ok() {
            if let Ok(out_type) = MFCreateMediaType() {
                let _ = out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video);
                let _ = out_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12);
                if reader.SetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, None, &out_type).is_ok() {
                    // Cap decoder worker threads to 1 to avoid spawning N per-core buffers.
                    let mut codec_api: *mut std::ffi::c_void = std::ptr::null_mut();
                    if reader
                        .GetServiceForStream(
                            MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                            &windows::core::GUID::zeroed(),
                            &ICodecAPI::IID,
                            &mut codec_api,
                        )
                        .is_ok()
                        && !codec_api.is_null()
                    {
                        let api = ICodecAPI::from_raw(codec_api);
                        let v1 = VARIANT::from(1u32);
                        let _ = api.SetValue(&CODECAPI_AVDecNumWorkerThreads, &v1);
                    }
                    let (r, w, h, f, nv12) = read_stream_meta(&reader, true)?;
                    return Ok((r, w, h, f, nv12, false));
                }
            }
        }
    }

    // Fallback: software/color-converted RGB32 reader (e.g. GIF or unsupported NV12 codecs).
    let mut attrs: Option<IMFAttributes> = None;
    let _ = MFCreateAttributes(&mut attrs, 1);
    if let Some(ref a) = attrs {
        let _ = a.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1);
    }
    let reader = MFCreateSourceReaderFromURL(PCWSTR(wide.as_ptr()), attrs.as_ref())
        .map_err(|e| format!("Unsupported format or unreadable video ({e}). Try converting to ASCII with FFmpeg."))?;
    let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
    reader
        .SetStreamSelection(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, true)
        .map_err(|e| format!("No video stream found ({e}). Try converting with FFmpeg."))?;
    let out_type = MFCreateMediaType().map_err(|e| e.to_string())?;
    let _ = out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video);
    let _ = out_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32);
    reader
        .SetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, None, &out_type)
        .map_err(|e| format!("Unsupported video codec for Direct mode ({e}). Try converting to ASCII with FFmpeg."))?;

    let (r, w, h, f, nv12) = read_stream_meta(&reader, false)?;
    Ok((r, w, h, f, nv12, false))
}

unsafe fn read_stream_meta(
    reader: &IMFSourceReader,
    is_nv12: bool,
) -> Result<(IMFSourceReader, u32, u32, f64, bool), String> {
    let cur_type = reader
        .GetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32)
        .map_err(|e| e.to_string())?;
    let frame_size = cur_type.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or((1920 << 32) | 1080);
    let vid_w = (frame_size >> 32) as u32;
    let vid_h = (frame_size & 0xFFFF_FFFF) as u32;

    let fps_packed = cur_type.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or((30 << 32) | 1);
    let num = (fps_packed >> 32) as f64;
    let den = (fps_packed & 0xFFFF_FFFF).max(1) as f64;
    let fps = (num / den).clamp(5.0, 120.0);
    Ok((reader.clone(), vid_w, vid_h, fps, is_nv12))
}

unsafe fn run_direct(
    path: &str,
    opts: Arc<LiveOptions>,
    sw_decode: bool,
    animate: bool,
    stop: &AtomicBool,
    manual_pause: &AtomicBool,
    mut ready: Option<&mut std::sync::mpsc::SyncSender<Result<bool, String>>>,
) -> Result<(), Error> {
    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET)?;

    let res = (|| -> Result<(), Error> {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let mut last_alpha = opts.alpha_byte();
        let mut last_brightness = opts.brightness_scale();
        let mut last_icons_vis = desktop_icons_visible();
        let mut anim_start: Option<Instant> = None;
        let initial_anim_t = if animate { 0.0 } else { 1.0 };
        let hw_video = !sw_decode;
        let mut host = attach_desktop_window(last_alpha)?;
        let (mut width, mut height) = (host.width(), host.height());
        let mut hwnd = host.hwnd;
        let mut backdrop = host.backdrop;
        let (mut swap, mut device, mut ctx, mut target) = match create_d3d_device_and_swap(hwnd, width, height, hw_video) {
            Ok(v) => v,
            Err(e) => {
                if IsWindow(Some(hwnd)).as_bool() {
                    let _ = DestroyWindow(hwnd);
                }
                return Err(e);
            }
        };

        let (mut reader, mut vid_w, mut vid_h, mut fps, mut is_nv12, mut is_dxgi_nv12) =
            open_mf_reader(path, &device, hw_video)?;
        set_active_path(if is_dxgi_nv12 {
            PATH_HW_NV12
        } else if is_nv12 {
            PATH_SW_NV12
        } else {
            PATH_RGB32
        });
        log_line(&format!(
            "direct open: {} {}x{} @{:.2}fps path={}",
            path,
            vid_w,
            vid_h,
            fps,
            if is_dxgi_nv12 {
                "hw_dxgi_nv12"
            } else if is_nv12 {
                "sw_nv12"
            } else {
                "rgb32"
            }
        ));
        let (mut cbuf, mut dconst) = set_aspect_cbuffer(&device, &ctx, vid_w, vid_h, width, height, is_nv12, last_brightness, initial_anim_t)?;
        let mut anim_atlas: Option<(ID3D11Texture2D, ID3D11ShaderResourceView)> = if animate {
            let atlas = create_anim_atlas(&device).ok();
            if let Some((_, ref srv)) = atlas {
                ctx.PSSetShaderResources(3, Some(&[Some(srv.clone())]));
            }
            atlas
        } else {
            None
        };

        let mut cpu_tex: Option<(ID3D11Texture2D, ID3D11ShaderResourceView)> = None;
        let mut nv12_tex: Option<(ID3D11Texture2D, ID3D11ShaderResourceView, ID3D11ShaderResourceView)> = None;
        let mut sw_nv12: Option<(ID3D11Texture2D, ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11ShaderResourceView)> = None;
        let mut msg = MSG::default();
        let mut first_frame = true;
        let mut device_lost = false;
        let mut last_shell_check = Instant::now();
        let mut backdrop_cache = BackdropCache::new();
        let mut next = Instant::now();
        let mut next_decode = Instant::now();
        let mut has_frame = false;
        let mut sel = SelectionTracker::new();

        loop {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    return Ok(());
                }
                DispatchMessageW(&msg);
            }

            let alpha_now = opts.alpha_byte();
            if alpha_now != last_alpha {
                last_alpha = alpha_now;
                host.apply_opacity(alpha_now);
            }

            // Watchdog + TaskbarCreated / WM_DISPLAYCHANGE / WM_DPICHANGED recovery.
            if device_lost || last_shell_check.elapsed() >= Duration::from_secs(1) {
                last_shell_check = Instant::now();
                let healthy = !device_lost && host.check_healthy(&mut last_icons_vis);
                if !healthy {
                    if device_lost {
                        log_line("direct: D3D11 device lost, recreating pipeline");
                        device_lost = false;
                    }
                    if IsWindow(Some(hwnd)).as_bool() {
                        let _ = DestroyWindow(hwnd);
                    }
                    std::thread::sleep(Duration::from_millis(400));
                    if let Ok(new_host) = attach_desktop_window(last_alpha) {
                        host = new_host;
                        hwnd = host.hwnd;
                        backdrop = host.backdrop;
                        width = host.width();
                        height = host.height();
                        backdrop_cache = BackdropCache::new();
                        if let Ok((s, d, c, t)) = create_d3d_device_and_swap(hwnd, width, height, hw_video) {
                            swap = s;
                            device = d;
                            ctx = c;
                            target = t;
                            cpu_tex = None;
                            nv12_tex = None;
                            sw_nv12 = None;
                            has_frame = false;
                            if let Ok((r, vw, vh, f, nv12, dxgi)) = open_mf_reader(path, &device, hw_video) {
                                reader = r;
                                vid_w = vw;
                                vid_h = vh;
                                fps = f;
                                is_nv12 = nv12;
                                is_dxgi_nv12 = dxgi;
                                set_active_path(if is_dxgi_nv12 {
                                    PATH_HW_NV12
                                } else if is_nv12 {
                                    PATH_SW_NV12
                                } else {
                                    PATH_RGB32
                                });
                                if let Ok((cb, dc)) = set_aspect_cbuffer(&device, &ctx, vid_w, vid_h, width, height, is_nv12, last_brightness, dconst.anim_t) {
                                    cbuf = cb;
                                    dconst = dc;
                                }
                            }
                            if dconst.anim_t < 1.0 {
                                anim_atlas = create_anim_atlas(&device).ok();
                                if let Some((_, ref srv)) = anim_atlas {
                                    ctx.PSSetShaderResources(3, Some(&[Some(srv.clone())]));
                                }
                            }
                            first_frame = true;
                        }
                    }
                    next = Instant::now();
                    next_decode = Instant::now();
                    continue;
                }
            }

            if let Some(b) = backdrop {
                if IsWindow(Some(b)).as_bool() {
                    backdrop_cache.sync(hwnd, b, host.monitor_rect);
                }
            }

            let anim_t = match anim_start {
                Some(t0) => (t0.elapsed().as_secs_f32() / ANIM_DURATION_SECS).min(1.0),
                None => if animate { 0.0 } else { 1.0 },
            };
            let animating = anim_t < 1.0;

            let policy = PausePolicy {
                on_battery: opts.pause_on_battery.load(Ordering::Relaxed),
                on_fullscreen: opts.pause_on_fullscreen.load(Ordering::Relaxed),
            };

            if !first_frame && !animating && should_pause(policy, manual_pause) {
                std::thread::sleep(Duration::from_millis(500));
                next = Instant::now();
                next_decode = Instant::now();
                continue;
            }

            let (sel_rect, sel_changed, _) = if opts.selection_box.load(Ordering::Relaxed) {
                sel.update(backdrop, hwnd)
            } else {
                let had = dconst.sel_rect[2] > dconst.sel_rect[0];
                ([0.0; 4], had, false)
            };
            let br_now = opts.brightness_scale();
            let br_changed = (br_now - last_brightness).abs() > 0.005;
            let anim_changed = (anim_t - dconst.anim_t).abs() > 0.001 || (anim_t >= 1.0 && dconst.anim_t < 1.0);
            if sel_changed || br_changed || anim_changed {
                dconst.sel_rect = sel_rect;
                dconst.brightness = br_now;
                dconst.anim_t = anim_t;
                last_brightness = br_now;
                ctx.UpdateSubresource(&cbuf, 0, None, (&dconst as *const DirectConstants).cast(), 0, 0);
            }
            if anim_t >= 1.0 && anim_atlas.is_some() {
                ctx.PSSetShaderResources(3, Some(&[None]));
                anim_atlas = None;
            }

            let eff_fps = opts.effective_fps(fps);
            let now = Instant::now();
            let should_decode = first_frame || !animating || now >= next_decode;
            if !should_decode && has_frame && (anim_changed || sel_changed || br_changed) {
                ctx.OMSetRenderTargets(Some(&[target.clone()]), None);
                ctx.Draw(3, 0);
                if is_device_lost(swap.Present(0, DXGI_PRESENT(0))) {
                    device_lost = true;
                    continue;
                }
            }
            if should_decode {
                next_decode = now + Duration::from_secs_f64(1.0 / eff_fps);
                let mut flags = 0u32;
                let mut sample: Option<IMFSample> = None;
                let hr = reader.ReadSample(
                    MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                    0,
                    None,
                    Some(&mut flags),
                    None,
                    Some(&mut sample),
                );
                if let Err(e) = hr {
                    return Err(format!("failed to decode video frame ({e})").into());
                }
                if (flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32) != 0 {
                    if let Ok((_, vw, vh, f, nv12)) = read_stream_meta(&reader, is_nv12) {
                        vid_w = vw;
                        vid_h = vh;
                        fps = f;
                        is_nv12 = nv12;
                        if let Ok((cb, dc)) = set_aspect_cbuffer(&device, &ctx, vid_w, vid_h, width, height, is_nv12, last_brightness, dconst.anim_t) {
                            cbuf = cb;
                            dconst = dc;
                        }
                    }
                }

                if (flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
                    let zero = windows::Win32::System::Com::StructuredStorage::PROPVARIANT::from(0i64);
                    let _ = reader.SetCurrentPosition(&windows::core::GUID::zeroed(), &zero);
                    next = Instant::now();
                    next_decode = Instant::now();
                    continue;
                }

                if let Some(sample) = sample {
                    // Prefer GetBufferByIndex(0) to avoid forcing an extra contiguous CPU buffer allocation.
                    let buf_opt = sample
                        .GetBufferByIndex(0)
                        .or_else(|_| sample.ConvertToContiguousBuffer());
                    if let Ok(buf) = buf_opt {
                        let mut rendered = false;
                        // Hardware GPU path: copy into a single reusable NV12 texture on the GPU.
                        // Avoids per-frame CreateShaderResourceView churn on Intel D3D11VA drivers.
                        if is_nv12 && is_dxgi_nv12 {
                            if let Ok(dxgi_buf) = buf.cast::<IMFDXGIBuffer>() {
                                let mut raw_tex: *mut std::ffi::c_void = std::ptr::null_mut();
                                if dxgi_buf.GetResource(&ID3D11Texture2D::IID, &mut raw_tex).is_ok() && !raw_tex.is_null() {
                                    let tex = ID3D11Texture2D::from_raw(raw_tex);
                                    let sub = dxgi_buf.GetSubresourceIndex().unwrap_or(0);
                                    if nv12_tex.is_none() {
                                        let mut tdesc = D3D11_TEXTURE2D_DESC::default();
                                        tex.GetDesc(&mut tdesc);
                                        let desc = D3D11_TEXTURE2D_DESC {
                                            Width: tdesc.Width,
                                            Height: tdesc.Height,
                                            MipLevels: 1,
                                            ArraySize: 1,
                                            Format: DXGI_FORMAT_NV12,
                                            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                                            Usage: D3D11_USAGE_DEFAULT,
                                            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                                            ..Default::default()
                                        };
                                        let mut dst = None;
                                        if device.CreateTexture2D(&desc, None, Some(&mut dst)).is_ok() {
                                            if let Some(dst) = dst {
                                                let y_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                                                    Format: DXGI_FORMAT_R8_UNORM,
                                                    ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2D,
                                                    Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                                                        Texture2D: D3D11_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1 },
                                                    },
                                                };
                                                let uv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                                                    Format: DXGI_FORMAT_R8G8_UNORM,
                                                    ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2D,
                                                    Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                                                        Texture2D: D3D11_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1 },
                                                    },
                                                };
                                                let (mut sy, mut suv) = (None, None);
                                                if device.CreateShaderResourceView(&dst, Some(&y_desc), Some(&mut sy)).is_ok()
                                                    && device.CreateShaderResourceView(&dst, Some(&uv_desc), Some(&mut suv)).is_ok()
                                                {
                                                    if let (Some(sy), Some(suv)) = (sy, suv) {
                                                        nv12_tex = Some((dst, sy, suv));
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    if let Some((ref dst, ref sy, ref suv)) = nv12_tex {
                                        ctx.CopySubresourceRegion(dst, 0, 0, 0, 0, &tex, sub, None);
                                        ctx.PSSetShaderResources(0, Some(&[Some(sy.clone()), Some(suv.clone()), None]));
                                        ctx.OMSetRenderTargets(Some(&[target.clone()]), None);
                                        ctx.Draw(3, 0);
                                        if is_device_lost(swap.Present(0, DXGI_PRESENT(0))) {
                                            device_lost = true;
                                            continue;
                                        }
                                        rendered = true;
                                        has_frame = true;
                                    }
                                }
                            }
                        }

                        // Software NV12 path: upload Y + UV planes directly to two minimal R8/R8G8 textures (zero DXVA pool).
                        if !rendered && is_nv12 {
                            let mut ptr: *mut u8 = std::ptr::null_mut();
                            let mut cur_len = 0u32;
                            if buf.Lock(&mut ptr, None, Some(&mut cur_len)).is_ok() && !ptr.is_null() {
                                if sw_nv12.is_none() {
                                    let y_desc = D3D11_TEXTURE2D_DESC {
                                        Width: vid_w,
                                        Height: vid_h,
                                        MipLevels: 1,
                                        ArraySize: 1,
                                        Format: DXGI_FORMAT_R8_UNORM,
                                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                                        Usage: D3D11_USAGE_DEFAULT,
                                        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                                        ..Default::default()
                                    };
                                    let uv_desc = D3D11_TEXTURE2D_DESC {
                                        Width: vid_w / 2,
                                        Height: vid_h / 2,
                                        MipLevels: 1,
                                        ArraySize: 1,
                                        Format: DXGI_FORMAT_R8G8_UNORM,
                                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                                        Usage: D3D11_USAGE_DEFAULT,
                                        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                                        ..Default::default()
                                    };
                                    let (mut yt, mut uvt) = (None, None);
                                    if device.CreateTexture2D(&y_desc, None, Some(&mut yt)).is_ok()
                                        && device.CreateTexture2D(&uv_desc, None, Some(&mut uvt)).is_ok()
                                    {
                                        if let (Some(yt), Some(uvt)) = (yt, uvt) {
                                            let (mut sy, mut suv) = (None, None);
                                            if device.CreateShaderResourceView(&yt, None, Some(&mut sy)).is_ok()
                                                && device.CreateShaderResourceView(&uvt, None, Some(&mut suv)).is_ok()
                                            {
                                                if let (Some(sy), Some(suv)) = (sy, suv) {
                                                    sw_nv12 = Some((yt, sy, uvt, suv));
                                                }
                                            }
                                        }
                                    }
                                }
                                if let Some((ref yt, ref sy, ref uvt, ref suv)) = sw_nv12 {
                                    let stride = if (cur_len as usize) == ((vid_w * vid_h * 3 / 2) as usize) {
                                        vid_w
                                    } else {
                                        (cur_len.saturating_mul(2) / (vid_h.max(1) * 3)).max(vid_w)
                                    };
                                    let y_bytes = (stride * vid_h) as usize;
                                    let uv_bytes = (stride * (vid_h / 2)) as usize;
                                    if (cur_len as usize) >= y_bytes + uv_bytes {
                                        ctx.UpdateSubresource(yt, 0, None, ptr.cast(), stride, 0);
                                        ctx.UpdateSubresource(uvt, 0, None, ptr.add(y_bytes).cast(), stride, 0);
                                        ctx.PSSetShaderResources(0, Some(&[Some(sy.clone()), Some(suv.clone()), None]));
                                        ctx.OMSetRenderTargets(Some(&[target.clone()]), None);
                                        ctx.Draw(3, 0);
                                        if is_device_lost(swap.Present(0, DXGI_PRESENT(0))) {
                                            let _ = buf.Unlock();
                                            device_lost = true;
                                            continue;
                                        }
                                        rendered = true;
                                        has_frame = true;
                                    }
                                }
                                let _ = buf.Unlock();
                            }
                        }

                        if !rendered && !is_nv12 {
                            let mut ptr: *mut u8 = std::ptr::null_mut();
                            let mut cur_len = 0u32;
                            if buf.Lock(&mut ptr, None, Some(&mut cur_len)).is_ok() && !ptr.is_null() {
                                if cpu_tex.is_none() {
                                    let desc = D3D11_TEXTURE2D_DESC {
                                        Width: vid_w,
                                        Height: vid_h,
                                        MipLevels: 1,
                                        ArraySize: 1,
                                        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                                        Usage: D3D11_USAGE_DEFAULT,
                                        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                                        ..Default::default()
                                    };
                                    if let Ok(mut t) = {
                                        let mut o = None;
                                        device.CreateTexture2D(&desc, None, Some(&mut o)).map(|_| o)
                                    } {
                                        if let Some(tex) = t.take() {
                                            let mut srv = None;
                                            if device.CreateShaderResourceView(&tex, None, Some(&mut srv)).is_ok() {
                                                if let Some(srv) = srv {
                                                    cpu_tex = Some((tex, srv));
                                                }
                                            }
                                        }
                                    }
                                }
                                if let Some((ref tex, ref srv)) = cpu_tex {
                                    ctx.UpdateSubresource(tex, 0, None, ptr.cast(), vid_w * 4, 0);
                                    ctx.PSSetShaderResources(2, Some(&[Some(srv.clone())]));
                                    ctx.OMSetRenderTargets(Some(&[target.clone()]), None);
                                    ctx.Draw(3, 0);
                                    if is_device_lost(swap.Present(0, DXGI_PRESENT(0))) {
                                        let _ = buf.Unlock();
                                        device_lost = true;
                                        continue;
                                    }
                                    has_frame = true;
                                }
                                let _ = buf.Unlock();
                            }
                        }

                        if first_frame && has_frame {
                            first_frame = false;
                            host.reveal();
                            if animate && anim_start.is_none() {
                                anim_start = Some(Instant::now());
                            }
                            if let Some(tx) = ready.take() {
                                let _ = tx.send(Ok(!is_nv12));
                            }
                        }
                    }
                }
            }

            let step = if animating {
                Duration::from_millis(33)
            } else {
                Duration::from_secs_f64(1.0 / eff_fps)
            };
            next += step;
            match next.checked_duration_since(Instant::now()) {
                Some(wait) => std::thread::sleep(wait),
                None => next = Instant::now(),
            }
        }

        set_active_path(PATH_IDLE);
        drop(anim_atlas);
        drop(nv12_tex);
        drop(sw_nv12);
        drop(cpu_tex);
        drop(reader);
        drop(cbuf);
        drop(target);
        drop(ctx);
        drop(swap);
        drop(device);
        if IsWindow(Some(hwnd)).as_bool() {
            let _ = DestroyWindow(hwnd);
        }
        refresh_desktop_after_destroy(host.progman);
        Ok(())
    })();

    let _ = MFShutdown();
    CoUninitialize();
    res
}
