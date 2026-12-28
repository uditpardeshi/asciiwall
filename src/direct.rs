//! Phase 1: Direct Mode — Still images via Windows Wallpaper API (zero background process),
//! and Original video/GIF playback via Windows Media Foundation + D3D11 hardware decoding.

use std::path::Path;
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
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::config::{AppConfig, LiveOptions};
use crate::pack::Error;
use crate::play::{
    apply_window_opacity, compile_cached, desktop_window, has_desktop_cover, log_line,
    place_above_cover, should_pause, trim_working_set, PausePolicy, PlayHandle, SelectionTracker,
};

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
Texture2D<float>  texY    : register(t0);
Texture2D<float2> texUV   : register(t1);
Texture2D<float4> texBGRA : register(t2);
SamplerState samLinear : register(s0);
cbuffer C : register(b0) {
    float2 uvScale;
    float2 uvOffset;
    uint is_nv12;
    float brightness;
    float2 _pad;
    float4 sel_rect;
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

float4 ps(VSOut i) : SV_Target {
    float3 rgb;
    if (is_nv12 == 0) {
        rgb = texBGRA.Sample(samLinear, i.uv).rgb;
    } else {
        float y = texY.Sample(samLinear, i.uv);
        float2 uv = texUV.Sample(samLinear, i.uv) - float2(0.5, 0.5);
        float yc = 1.164383 * max(y - 0.062745, 0.0);
        float r = yc + 1.792741 * uv.y;
        float g = yc - 0.213249 * uv.x - 0.532909 * uv.y;
        float b = yc + 2.112402 * uv.x;
        rgb = saturate(float3(r, g, b));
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

unsafe fn compile_direct(name: &str, entry: windows::core::PCSTR, target: windows::core::PCSTR) -> Result<Vec<u8>, Error> {
    compile_cached(name, DIRECT_SHADER, entry, target)
}

pub fn play(path: &str) -> Result<(), Error> {
    let stop = Arc::new(AtomicBool::new(false));
    let paused = Arc::new(AtomicBool::new(false));
    let opts = Arc::new(LiveOptions::from_config(&AppConfig::default()));
    let res = unsafe { run_direct(path, opts, &stop, &paused, None) };
    if let Err(ref e) = res {
        log_line(&format!("direct play error: {e}"));
    }
    res
}

pub fn spawn(path: String, opts: Arc<LiveOptions>) -> Result<PlayHandle, String> {
    let stop = Arc::new(AtomicBool::new(false));
    let paused = Arc::new(AtomicBool::new(false));
    let stop_clone = Arc::clone(&stop);
    let paused_clone = Arc::clone(&paused);
    let (tx, rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);

    let thread = std::thread::spawn(move || {
        let mut ready = Some(tx);
        if let Err(e) = unsafe { run_direct(&path, opts, &stop_clone, &paused_clone, ready.as_mut()) } {
            log_line(&format!("direct run error: {e}"));
            if let Some(tx) = ready.take() {
                let _ = tx.send(Err(e.to_string()));
            }
        }
    });

    match rx.recv() {
        Ok(Ok(())) => Ok(PlayHandle { stop, paused, thread: Some(thread) }),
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
) -> Result<(IDXGISwapChain, ID3D11Device, ID3D11DeviceContext, Option<ID3D11RenderTargetView>), Error> {
    let swap_desc = DXGI_SWAP_CHAIN_DESC {
        BufferDesc: DXGI_MODE_DESC {
            Width: width as u32,
            Height: height as u32,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            ..Default::default()
        },
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        BufferCount: 1,
        OutputWindow: hwnd,
        Windowed: true.into(),
        SwapEffect: DXGI_SWAP_EFFECT_DISCARD,
        Flags: 0,
    };
    let (mut swap, mut device, mut ctx) = (None, None, None);
    D3D11CreateDeviceAndSwapChain(
        None,
        D3D_DRIVER_TYPE_HARDWARE,
        HMODULE::default(),
        D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        None,
        D3D11_SDK_VERSION,
        Some(&swap_desc),
        Some(&mut swap),
        Some(&mut device),
        None,
        Some(&mut ctx),
    )?;
    let swap = swap.ok_or("no swap chain")?;
    let device = device.ok_or("no device")?;
    let ctx = ctx.ok_or("no context")?;
    if let Ok(mt) = device.cast::<ID3D11Multithread>() {
        let _ = mt.SetMultithreadProtected(true);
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
    _pad: [f32; 2],
    sel_rect: [f32; 4],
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
        _pad: [0.0; 2],
        sel_rect: [0.0; 4],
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
) -> Result<(IMFSourceReader, u32, u32, f64, bool), String> {
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();

    // Try hardware D3D11 decoding with NV12 first.
    let mut token = 0u32;
    let mut manager: Option<IMFDXGIDeviceManager> = None;
    if MFCreateDXGIDeviceManager(&mut token, &mut manager).is_ok() {
        if let Some(manager) = manager {
            if manager.ResetDevice(device, token).is_ok() {
                let mut attrs: Option<IMFAttributes> = None;
                if MFCreateAttributes(&mut attrs, 2).is_ok() {
                    if let Some(attrs) = attrs {
                        let _ = attrs.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &manager);
                        let _ = attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);
                        if let Ok(reader) = MFCreateSourceReaderFromURL(PCWSTR(wide.as_ptr()), &attrs) {
                            let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
                            if reader.SetStreamSelection(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, true).is_ok() {
                                if let Ok(out_type) = MFCreateMediaType() {
                                    let _ = out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video);
                                    let _ = out_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12);
                                    if reader.SetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, None, &out_type).is_ok() {
                                        return read_stream_meta(&reader, true);
                                    }
                                }
                            }
                        }
                    }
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

    read_stream_meta(&reader, false)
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
    stop: &AtomicBool,
    manual_pause: &AtomicBool,
    mut ready: Option<&mut std::sync::mpsc::SyncSender<Result<(), String>>>,
) -> Result<(), Error> {
    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET)?;

    let res = (|| -> Result<(), Error> {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let (mut width, mut height) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
        let mut last_alpha = opts.alpha_byte();
        let mut last_brightness = opts.brightness_scale();
        let mut last_cover_pref = opts.keep_above_cover.load(Ordering::Relaxed);
        let (mut hwnd, mut cover) = desktop_window(width, height, last_cover_pref, last_alpha)?;
        let (mut swap, mut device, mut ctx, mut target) =
            create_d3d_device_and_swap(hwnd, width, height)?;

        let (mut reader, mut vid_w, mut vid_h, mut fps, mut is_nv12) = open_mf_reader(path, &device)?;
        let (mut cbuf, mut dconst) = set_aspect_cbuffer(&device, &ctx, vid_w, vid_h, width, height, is_nv12, last_brightness)?;

        let mut cpu_tex: Option<(ID3D11Texture2D, ID3D11ShaderResourceView)> = None;
        let mut nv12_tex: Option<(ID3D11Texture2D, ID3D11ShaderResourceView, ID3D11ShaderResourceView)> = None;
        let mut msg = MSG::default();
        let mut first_frame = true;
        let mut next = Instant::now();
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
                apply_window_opacity(hwnd, alpha_now);
            }

            let cover_pref = opts.keep_above_cover.load(Ordering::Relaxed);
            let cover_pref_changed = cover_pref != last_cover_pref;
            if cover_pref_changed {
                last_cover_pref = cover_pref;
            }

            let (cur_w, cur_h) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
            let cover_lost = cover.is_some_and(|c| !IsWindow(Some(c)).as_bool());
            let cover_appeared = cover_pref && cover.is_none() && has_desktop_cover();
            if !IsWindow(Some(hwnd)).as_bool() || cur_w != width || cur_h != height || cover_lost || cover_appeared || cover_pref_changed {
                if IsWindow(Some(hwnd)).as_bool() {
                    let _ = DestroyWindow(hwnd);
                }
                std::thread::sleep(Duration::from_millis(400));
                width = cur_w;
                height = cur_h;
                if let Ok((new_hwnd, new_cover)) = desktop_window(width, height, cover_pref, last_alpha) {
                    hwnd = new_hwnd;
                    cover = new_cover;
                    if let Ok((s, d, c, t)) = create_d3d_device_and_swap(hwnd, width, height) {
                        swap = s;
                        device = d;
                        ctx = c;
                        target = t;
                        cpu_tex = None;
                        nv12_tex = None;
                        if let Ok((r, vw, vh, f, nv12)) = open_mf_reader(path, &device) {
                            reader = r;
                            vid_w = vw;
                            vid_h = vh;
                            fps = f;
                            is_nv12 = nv12;
                            if let Ok((cb, dc)) = set_aspect_cbuffer(&device, &ctx, vid_w, vid_h, width, height, is_nv12, last_brightness) {
                                cbuf = cb;
                                dconst = dc;
                            }
                        }
                        first_frame = true;
                    }
                }
                next = Instant::now();
                continue;
            }

            if let Some(c) = cover {
                if IsWindow(Some(c)).as_bool() {
                    place_above_cover(hwnd, c, width, height);
                }
            }

            let policy = PausePolicy {
                on_battery: opts.pause_on_battery.load(Ordering::Relaxed),
                on_fullscreen: opts.pause_on_fullscreen.load(Ordering::Relaxed),
            };

            if !first_frame && should_pause(policy, manual_pause) {
                std::thread::sleep(Duration::from_millis(500));
                next = Instant::now();
                continue;
            }

            let (sel_rect, sel_changed, _) = if opts.selection_box.load(Ordering::Relaxed) {
                sel.update(cover, hwnd)
            } else {
                let had = dconst.sel_rect[2] > dconst.sel_rect[0];
                ([0.0; 4], had, false)
            };
            let br_now = opts.brightness_scale();
            let br_changed = (br_now - last_brightness).abs() > 0.005;
            if sel_changed || br_changed {
                dconst.sel_rect = sel_rect;
                dconst.brightness = br_now;
                last_brightness = br_now;
                ctx.UpdateSubresource(&cbuf, 0, None, (&dconst as *const DirectConstants).cast(), 0, 0);
            }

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
                    if let Ok((cb, dc)) = set_aspect_cbuffer(&device, &ctx, vid_w, vid_h, width, height, is_nv12, last_brightness) {
                        cbuf = cb;
                        dconst = dc;
                    }
                }
            }

            if (flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
                let zero = windows::Win32::System::Com::StructuredStorage::PROPVARIANT::from(0i64);
                let _ = reader.SetCurrentPosition(&windows::core::GUID::zeroed(), &zero);
                next = Instant::now();
                continue;
            }

            if let Some(sample) = sample {
                if let Ok(buf) = sample.ConvertToContiguousBuffer() {
                    let mut rendered = false;
                    // Hardware GPU path: keep NV12 frame on the GPU via CopySubresourceRegion.
                    if is_nv12 {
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
                                    let _ = swap.Present(0, DXGI_PRESENT(0));
                                    rendered = true;
                                }
                            }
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
                                let _ = swap.Present(0, DXGI_PRESENT(0));
                            }
                            let _ = buf.Unlock();
                        }
                    }

                    if first_frame {
                        first_frame = false;
                        trim_working_set();
                        if let Some(tx) = ready.take() {
                            let _ = tx.send(Ok(()));
                        }
                    }
                }
            }

            let eff_fps = opts.effective_fps(fps);
            next += Duration::from_secs_f64(1.0 / eff_fps);
            match next.checked_duration_since(Instant::now()) {
                Some(wait) => std::thread::sleep(wait),
                None => next = Instant::now(),
            }
        }

        if IsWindow(Some(hwnd)).as_bool() {
            let _ = DestroyWindow(hwnd);
        }
        Ok(())
    })();

    let _ = MFShutdown();
    CoUninitialize();
    res
}
