//! [`PlatformCapture`] on Windows.
//!
//! * Frames: Desktop Duplication. The GPU halves the image down a mip
//!   chain to the smallest level at least the analysis size, so only a few
//!   hundred kilobytes cross to the CPU, which averages them to luma.
//!   Duplication says when the desktop image changed and where (its dirty
//!   and move rectangles, the frame's hints); a tick without a change is
//!   reported unchanged without touching the GPU. Frames are scaled luma
//!   that stays in the process.
//! * Screenshots: GDI, the region only. Password fields and credential
//!   stores' windows are found before and again after the pixels are
//!   taken, and blacked out before the frame leaves this module.
//! * Text: Windows OCR, on the masked frame.
//!
//! The overlay is kept out of both (`WDA_EXCLUDEFROMCAPTURE`).

#![allow(unsafe_code)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use deskmage_core::events::EventRouter;
use deskmage_core::frame::LumaView;
use deskmage_core::geometry::{DisplayInfo, IRect, Rect};
use deskmage_core::platform::{
    CaptureConfig, OcrText, PlatformCapture, PlatformError, PlatformFuture, PlatformResult,
    StreamHandle,
};
use deskmage_core::privacy::{MaskedFrame, PixelFormat, RawFrame, SecureFieldMask};
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Security::Cryptography::CryptographicBuffer;
use windows::Win32::Foundation::{HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D11_SRV_DIMENSION_TEXTURE2D};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
    D3D11_RESOURCE_MISC_GENERATE_MIPS, D3D11_SDK_VERSION, D3D11_SHADER_RESOURCE_VIEW_DESC,
    D3D11_SHADER_RESOURCE_VIEW_DESC_0, D3D11_TEX2D_SRV, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
    ID3D11ShaderResourceView, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
    DXGI_OUTDUPL_MOVE_RECT, DXGI_OUTPUT_DESC, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1,
    IDXGIOutputDuplication, IDXGIResource,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC, CreateDIBSection,
    DEVMODEW, DIB_RGB_COLORS, DeleteDC, DeleteObject, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW,
    GdiFlush, GetDC, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::core::{Interface, PCWSTR};

use super::a11y::WinAccessibility;
use super::com::{Com, err};
use crate::screen::{self, Rotation};
use crate::stop::Stop;

/// How long to wait before trying Desktop Duplication again after it is
/// lost to a secure desktop (a UAC prompt, the lock screen).
const RETRY: Duration = Duration::from_secs(1);

fn rect_of(r: RECT) -> Rect {
    crate::screen::rect_from_edges(r.left, r.top, r.right, r.bottom)
}

/// One display: an adapter's output attached to the desktop.
struct Output {
    id: u32,
    adapter: IDXGIAdapter1,
    output: IDXGIOutput1,
    name: String,
    frame: Rect,
}

/// The displays, the primary (at the desktop's origin) first.
fn outputs() -> PlatformResult<Vec<Output>> {
    let e = err("DXGI");
    let mut out = Vec::new();
    // SAFETY: DXGI enumeration; the descriptors are plain data.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(&e)?;
        let mut a = 0;
        while let Ok(adapter) = factory.EnumAdapters1(a) {
            let mut o = 0;
            while let Ok(output) = adapter.EnumOutputs(o) {
                o += 1;
                let Ok(desc) = output.GetDesc() else { continue };
                if !desc.AttachedToDesktop.as_bool() {
                    continue;
                }
                let Ok(output) = output.cast::<IDXGIOutput1>() else {
                    continue;
                };
                let name = device_name(&desc);
                out.push(Output {
                    id: screen::display_id(&name, out.len()),
                    adapter: adapter.clone(),
                    output,
                    name,
                    frame: rect_of(desc.DesktopCoordinates),
                });
            }
            a += 1;
        }
    }
    out.sort_by_key(|o| !(o.frame.x == 0.0 && o.frame.y == 0.0));
    Ok(out)
}

fn device_name(desc: &DXGI_OUTPUT_DESC) -> String {
    let n = desc
        .DeviceName
        .iter()
        .position(|c| *c == 0)
        .unwrap_or(desc.DeviceName.len());
    String::from_utf16_lossy(&desc.DeviceName[..n])
}

fn refresh_rate(device: &str) -> Option<u32> {
    let name: Vec<u16> = device.encode_utf16().chain([0]).collect();
    let mut mode = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    // SAFETY: a NUL-terminated name and a DEVMODEW with its size set.
    let ok =
        unsafe { EnumDisplaySettingsW(PCWSTR(name.as_ptr()), ENUM_CURRENT_SETTINGS, &mut mode) };
    (ok.as_bool() && mode.dmDisplayFrequency > 1).then_some(mode.dmDisplayFrequency)
}

/// The displays, the primary first, in global (physical) pixels.
pub fn displays() -> PlatformResult<Vec<DisplayInfo>> {
    let _com = Com::init();
    Ok(outputs()?
        .into_iter()
        .map(|o| DisplayInfo {
            id: o.id,
            frame: o.frame,
            // Global coordinates are physical pixels on Windows.
            scale: 1.0,
            max_fps: refresh_rate(&o.name).unwrap_or(60),
        })
        .collect())
}

/// The displays' device names, for `deskmage doctor`.
pub fn output_names() -> Result<Vec<String>, String> {
    let _com = Com::init();
    outputs()
        .map(|o| o.into_iter().map(|o| o.name).collect())
        .map_err(|e| e.to_string())
}

/// The languages Windows OCR can read, for `deskmage doctor`.
pub fn ocr_languages() -> Result<Vec<String>, String> {
    let _com = Com::init();
    let langs = OcrEngine::AvailableRecognizerLanguages().map_err(|e| e.message())?;
    Ok(langs
        .into_iter()
        .filter_map(|l| l.LanguageTag().ok())
        .map(|t| t.to_string_lossy())
        .collect())
}

/// What the GPU keeps between frames.
struct Chain {
    /// The desktop at full size with its mip chain (when reduced at all).
    mips: Option<(ID3D11Texture2D, ID3D11ShaderResourceView)>,
    /// The level read back, at its size, for the CPU.
    staging: ID3D11Texture2D,
    level: u32,
    size: (u32, u32),
    format_ok: bool,
}

/// A duplication of one display.
struct Duplication {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    dup: IDXGIOutputDuplication,
    /// The image's size (before rotation) and how the desktop turns it.
    size: (u32, u32),
    rotation: Rotation,
    /// The analysis frame's size, before rotation.
    target: (u32, u32),
    chain: Option<Chain>,
}

/// A new desktop image, reduced to luma.
struct Luma {
    data: Vec<u8>,
    width: u32,
    height: u32,
    hints: Option<Vec<IRect>>,
}

enum Next {
    Unchanged,
    Changed(Luma),
    Lost,
}

impl Duplication {
    fn open(display: Option<u32>, analysis: u32) -> PlatformResult<(Duplication, Rect)> {
        let outs = outputs()?;
        let o = match display {
            Some(id) => outs.into_iter().find(|o| o.id == id),
            None => outs.into_iter().next(),
        }
        .ok_or_else(|| PlatformError::NotFound("no such display".into()))?;
        let e = err("Desktop Duplication");
        let mut device = None;
        let mut context = None;
        // SAFETY: device creation on the output's own adapter, out pointers
        // valid for the call; the duplication is of that output.
        let (device, context, dup) = unsafe {
            D3D11CreateDevice(
                &o.adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(&e)?;
            let device: ID3D11Device =
                device.ok_or_else(|| PlatformError::Backend("no D3D11 device".into()))?;
            let context: ID3D11DeviceContext =
                context.ok_or_else(|| PlatformError::Backend("no D3D11 context".into()))?;
            let dup = o.output.DuplicateOutput(&device).map_err(&e)?;
            (device, context, dup)
        };
        // SAFETY: a getter on the live duplication.
        let desc = unsafe { dup.GetDesc() };
        let size = (desc.ModeDesc.Width, desc.ModeDesc.Height);
        let target = screen::analysis_size(size.0, size.1, analysis.clamp(16, 4096));
        Ok((
            Duplication {
                device,
                context,
                dup,
                size,
                rotation: Rotation::from_dxgi(desc.Rotation.0),
                target,
                chain: None,
            },
            o.frame,
        ))
    }

    /// The textures for frames of `tex`'s format at this size.
    fn chain(&mut self, tex: &ID3D11Texture2D) -> PlatformResult<&Chain> {
        if self.chain.is_none() {
            let e = err("frame textures");
            let mut d = D3D11_TEXTURE2D_DESC::default();
            // SAFETY: a getter on a live texture; textures and a view made
            // by the live device, out pointers valid for each call.
            let chain = unsafe {
                tex.GetDesc(&mut d);
                let (w, h) = self.size;
                let level = screen::mip_level(w, h, self.target.0, self.target.1);
                let mips = if level > 0 {
                    let desc = D3D11_TEXTURE2D_DESC {
                        Width: w,
                        Height: h,
                        MipLevels: level + 1,
                        ArraySize: 1,
                        Format: d.Format,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Usage: D3D11_USAGE_DEFAULT,
                        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0)
                            as u32,
                        CPUAccessFlags: 0,
                        MiscFlags: D3D11_RESOURCE_MISC_GENERATE_MIPS.0 as u32,
                    };
                    let mut t = None;
                    self.device
                        .CreateTexture2D(&desc, None, Some(&mut t))
                        .map_err(&e)?;
                    let t: ID3D11Texture2D =
                        t.ok_or_else(|| PlatformError::Backend("no mip texture".into()))?;
                    let view = D3D11_SHADER_RESOURCE_VIEW_DESC {
                        Format: d.Format,
                        ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2D,
                        Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                            Texture2D: D3D11_TEX2D_SRV {
                                MostDetailedMip: 0,
                                MipLevels: level + 1,
                            },
                        },
                    };
                    let mut srv = None;
                    self.device
                        .CreateShaderResourceView(&t, Some(&view), Some(&mut srv))
                        .map_err(&e)?;
                    let srv = srv.ok_or_else(|| PlatformError::Backend("no mip view".into()))?;
                    Some((t, srv))
                } else {
                    None
                };
                let size = ((w >> level).max(1), (h >> level).max(1));
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: size.0,
                    Height: size.1,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: d.Format,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    MiscFlags: 0,
                };
                let mut staging = None;
                self.device
                    .CreateTexture2D(&desc, None, Some(&mut staging))
                    .map_err(&e)?;
                Chain {
                    mips,
                    staging: staging
                        .ok_or_else(|| PlatformError::Backend("no staging texture".into()))?,
                    level,
                    size,
                    format_ok: d.Format == DXGI_FORMAT_B8G8R8A8_UNORM,
                }
            };
            self.chain = Some(chain);
        }
        self.chain
            .as_ref()
            .ok_or_else(|| PlatformError::Backend("no frame textures".into()))
    }

    /// Where the image changed (image pixels: left, top, right, bottom);
    /// `None` when Windows does not say.
    fn changed_rects(
        &mut self,
        info: &DXGI_OUTDUPL_FRAME_INFO,
    ) -> Option<Vec<(i32, i32, i32, i32)>> {
        let total = info.TotalMetadataBufferSize as usize;
        if total == 0 {
            return None;
        }
        let move_size = size_of::<DXGI_OUTDUPL_MOVE_RECT>();
        let mut moves = vec![DXGI_OUTDUPL_MOVE_RECT::default(); total / move_size + 1];
        let mut dirty = vec![RECT::default(); total / size_of::<RECT>() + 1];
        let (mut moves_used, mut dirty_used) = (0u32, 0u32);
        // SAFETY: each buffer holds at least `total` bytes of its own
        // record type; each call writes at most the byte size passed and
        // says how many bytes it wrote.
        unsafe {
            self.dup
                .GetFrameMoveRects(
                    (moves.len() * move_size) as u32,
                    moves.as_mut_ptr(),
                    &mut moves_used,
                )
                .ok()?;
            self.dup
                .GetFrameDirtyRects(
                    (dirty.len() * size_of::<RECT>()) as u32,
                    dirty.as_mut_ptr(),
                    &mut dirty_used,
                )
                .ok()?;
        }
        moves.truncate(moves_used as usize / move_size);
        dirty.truncate(dirty_used as usize / size_of::<RECT>());
        let mut rects = Vec::with_capacity(moves.len() * 2 + dirty.len());
        for m in &moves {
            let d = m.DestinationRect;
            let (w, h) = (
                d.right.saturating_sub(d.left),
                d.bottom.saturating_sub(d.top),
            );
            rects.push((d.left, d.top, d.right, d.bottom));
            rects.push((
                m.SourcePoint.x,
                m.SourcePoint.y,
                m.SourcePoint.x.saturating_add(w),
                m.SourcePoint.y.saturating_add(h),
            ));
        }
        rects.extend(dirty.iter().map(|r| (r.left, r.top, r.right, r.bottom)));
        Some(rects)
    }

    /// The desktop now, if its image changed since the last call.
    fn next(&mut self) -> PlatformResult<Next> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        // SAFETY: out pointers valid for the call; a frame acquired is
        // released below on every path.
        match unsafe { self.dup.AcquireNextFrame(0, &mut info, &mut resource) } {
            Ok(()) => {}
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(Next::Unchanged),
            Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => return Ok(Next::Lost),
            Err(e) => return Err(err("Desktop Duplication")(e)),
        }
        let result = self.read(&info, resource);
        // SAFETY: releases the frame acquired above.
        let _ = unsafe { self.dup.ReleaseFrame() };
        result
    }

    fn read(
        &mut self,
        info: &DXGI_OUTDUPL_FRAME_INFO,
        resource: Option<IDXGIResource>,
    ) -> PlatformResult<Next> {
        // Only the pointer moved: the image is the same.
        if info.LastPresentTime == 0 {
            return Ok(Next::Unchanged);
        }
        let tex: ID3D11Texture2D = resource
            .ok_or_else(|| PlatformError::Backend("a frame without an image".into()))?
            .cast()
            .map_err(err("the desktop image"))?;
        let rects = self.changed_rects(info);
        let (target, size, rotation) = (self.target, self.size, self.rotation);
        let context = self.context.clone();
        let chain = self.chain(&tex)?;
        if !chain.format_ok {
            return Err(PlatformError::Unsupported(
                "the desktop image is not 8-bit BGRA".into(),
            ));
        }
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: copies between textures of one format made by this
        // device; the staging texture is mapped for reading, read within
        // its row pitch and height, and unmapped.
        let luma = unsafe {
            match &chain.mips {
                Some((mips, srv)) => {
                    context.CopySubresourceRegion(mips, 0, 0, 0, 0, &tex, 0, None);
                    context.GenerateMips(srv);
                    context.CopySubresourceRegion(
                        &chain.staging,
                        0,
                        0,
                        0,
                        0,
                        mips,
                        chain.level,
                        None,
                    );
                }
                None => context.CopySubresourceRegion(&chain.staging, 0, 0, 0, 0, &tex, 0, None),
            }
            context
                .Map(&chain.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(err("read the frame"))?;
            let (w, h) = chain.size;
            let pitch = mapped.RowPitch as usize;
            let bytes = std::slice::from_raw_parts(mapped.pData as *const u8, pitch * h as usize);
            let luma = screen::luma_box(bytes, w, h, pitch, target.0, target.1);
            context.Unmap(&chain.staging, 0);
            luma
        };
        let (data, width, height) = screen::rotate(&luma, target.0, target.1, rotation);
        // Hints are in the image's own orientation: only kept unturned. A
        // present that names no rectangle gives no hint (the whole frame
        // is compared).
        let hints = rects
            .filter(|r| rotation == Rotation::None && !r.is_empty())
            .map(|r| screen::scale_hints(&r, size, target));
        Ok(Next::Changed(Luma {
            data,
            width,
            height,
            hints,
        }))
    }
}

/// Stream frames of `display` to the router until stopped.
fn run_frames(display: Option<u32>, cfg: CaptureConfig, router: Arc<EventRouter>, stop: Stop) {
    let _com = Com::init();
    let tick = Duration::from_secs(1) / cfg.max_fps.clamp(1, 240);
    let mut dup: Option<(Duplication, Rect)> = None;
    let mut last: Option<Vec<u8>> = None;
    let mut seq = 1u64;
    let mut next = Instant::now();
    while !stop.is_set() {
        if dup.is_none() {
            match Duplication::open(display, cfg.analysis_width) {
                Ok(d) => {
                    dup = Some(d);
                    last = None;
                }
                // A secure desktop, a mode change, a display going away:
                // try again shortly.
                Err(_) => {
                    if stop.wait(RETRY) {
                        return;
                    }
                    continue;
                }
            }
        }
        let Some((d, region)) = dup.as_mut() else {
            continue;
        };
        match d.next() {
            Ok(Next::Changed(l)) if last.as_ref() != Some(&l.data) => {
                router.frame(&LumaView {
                    width: l.width,
                    height: l.height,
                    stride: l.width as usize,
                    data: &l.data,
                    seq,
                    region: *region,
                    hints: l.hints.as_deref(),
                });
                last = Some(l.data);
            }
            Ok(Next::Changed(_) | Next::Unchanged) => {
                router.unchanged_frame(seq);
            }
            Ok(Next::Lost) | Err(_) => {
                dup = None;
                continue;
            }
        }
        seq += 1;
        let now = Instant::now();
        next += tick;
        if next < now {
            next = now + tick;
        }
        if stop.wait(next - now) {
            return;
        }
    }
}

/// The pixels of `region` (global pixels, clipped to whole pixels) as
/// BGRA, opaque.
fn grab(region: Rect) -> PlatformResult<(Vec<u8>, u32, u32, Rect)> {
    let (x, y) = (region.x.floor() as i32, region.y.floor() as i32);
    let w = (region.max_x().ceil() as i32 - x).max(0);
    let h = (region.max_y().ceil() as i32 - y).max(0);
    if w == 0 || h == 0 || w > 16384 || h > 16384 {
        return Err(PlatformError::Backend(format!(
            "a screenshot of {w}×{h} pixels"
        )));
    }
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            // Top-down rows.
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let len = w as usize * h as usize * 4;
    // SAFETY: GDI objects made here are selected, used and released in
    // order on this thread; the DIB's bits are `len` bytes (32 bits per
    // pixel, top-down, no row padding at 32 bits) until it is deleted,
    // and are copied out after GdiFlush finished the blit.
    unsafe {
        let screen_dc = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen_dc));
        let mut bits: *mut core::ffi::c_void = core::ptr::null_mut();
        let dib = CreateDIBSection(Some(mem), &info, DIB_RGB_COLORS, &mut bits, None, 0);
        let result = match dib {
            Ok(dib) if !bits.is_null() => {
                let old = SelectObject(mem, dib.into());
                let blit = BitBlt(mem, 0, 0, w, h, Some(screen_dc), x, y, SRCCOPY | CAPTUREBLT);
                let _ = GdiFlush();
                let out = blit.map(|()| {
                    let mut px = std::slice::from_raw_parts(bits as *const u8, len).to_vec();
                    for p in px.as_chunks_mut::<4>().0 {
                        p[3] = 255;
                    }
                    px
                });
                SelectObject(mem, old);
                let _ = DeleteObject(dib.into());
                out.map_err(err("the screen's pixels"))
            }
            Ok(dib) => {
                let _ = DeleteObject(dib.into());
                Err(PlatformError::Backend("no screenshot buffer".into()))
            }
            Err(e) => Err(err("a screenshot buffer")(e)),
        };
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen_dc);
        let px = result?;
        let covered = Rect::new(f64::from(x), f64::from(y), f64::from(w), f64::from(h));
        Ok((px, w as u32, h as u32, covered))
    }
}

/// A masked frame's pixels as Windows OCR takes them: BGRA rows without
/// padding.
struct OcrInput {
    bytes: Vec<u8>,
    width: u32,
    height: u32,
    region: Rect,
}

impl OcrInput {
    fn of(frame: &MaskedFrame) -> PlatformResult<OcrInput> {
        if frame.format() != PixelFormat::Bgra8 {
            return Err(PlatformError::Unsupported(
                "OCR of a frame that is not BGRA".into(),
            ));
        }
        let (w, h) = (frame.width(), frame.height());
        let row = w as usize * 4;
        let mut bytes = Vec::with_capacity(row * h as usize);
        for y in 0..h as usize {
            let start = y * frame.stride();
            bytes.extend_from_slice(&frame.pixels()[start..start + row]);
        }
        Ok(OcrInput {
            bytes,
            width: w,
            height: h,
            region: frame.region(),
        })
    }
}

/// Text in a masked frame, by Windows OCR, in global coordinates.
fn ocr(input: OcrInput) -> PlatformResult<Vec<OcrText>> {
    let _com = Com::init();
    let e = |what: &'static str| {
        move |x: windows_core::Error| PlatformError::Backend(format!("{what}: {}", x.message()))
    };
    let (w, h) = (input.width, input.height);
    let max = OcrEngine::MaxImageDimension().unwrap_or(10_000);
    if w > max || h > max {
        return Err(PlatformError::Unsupported(format!(
            "Windows OCR reads images up to {max} pixels a side; this one is {w}×{h}"
        )));
    }
    let engine = OcrEngine::TryCreateFromUserProfileLanguages().map_err(|_| {
        PlatformError::Unsupported(
            "Windows OCR has no language: add one with its text recognition in Settings".into(),
        )
    })?;
    let buffer = CryptographicBuffer::CreateFromByteArray(&input.bytes).map_err(e("OCR buffer"))?;
    let bitmap =
        SoftwareBitmap::CreateCopyFromBuffer(&buffer, BitmapPixelFormat::Bgra8, w as i32, h as i32)
            .map_err(e("OCR bitmap"))?;
    let result = engine
        .RecognizeAsync(&bitmap)
        .map_err(e("OCR"))?
        .join()
        .map_err(e("OCR"))?;
    let region = input.region;
    let (sx, sy) = (region.w / f64::from(w), region.h / f64::from(h));
    let mut out = Vec::new();
    for line in result.Lines().map_err(e("OCR lines"))? {
        let text = line.Text().map(|t| t.to_string_lossy()).unwrap_or_default();
        if text.trim().is_empty() {
            continue;
        }
        let mut bounds: Option<Rect> = None;
        for word in line.Words().map_err(e("OCR words"))? {
            if let Ok(b) = word.BoundingRect() {
                let r = Rect::new(
                    region.x + f64::from(b.X) * sx,
                    region.y + f64::from(b.Y) * sy,
                    f64::from(b.Width) * sx,
                    f64::from(b.Height) * sy,
                );
                bounds = Some(bounds.map_or(r, |a| a.union(&r)));
            }
        }
        out.push(OcrText {
            text,
            // Windows OCR does not say how sure it is.
            confidence: 1.0,
            frame: bounds.unwrap_or(region),
        });
    }
    Ok(out)
}

/// Run blocking work on a thread of its own and await it.
async fn off_thread<T: Send + 'static>(
    name: &str,
    f: impl FnOnce() -> PlatformResult<T> + Send + 'static,
) -> PlatformResult<T> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let _ = tx.send(f());
        })
        .map_err(|e| PlatformError::Backend(format!("{e}")))?;
    rx.await
        .map_err(|_| PlatformError::Backend("a capture thread ended".into()))?
}

/// Screen capture on Windows. It asks accessibility where password
/// fields are, so it has the accessibility backend.
pub struct WinCapture {
    a11y: Arc<WinAccessibility>,
}

impl WinCapture {
    pub fn new(a11y: Arc<WinAccessibility>) -> Self {
        super::system::dpi_aware();
        WinCapture { a11y }
    }
}

impl PlatformCapture for WinCapture {
    fn displays(&self) -> PlatformResult<Vec<DisplayInfo>> {
        displays()
    }

    fn start_frames(
        &self,
        cfg: CaptureConfig,
        router: Arc<EventRouter>,
    ) -> PlatformResult<StreamHandle> {
        let stop = Stop::default();
        let stopping = stop.clone();
        let display = cfg.display_id;
        let thread = std::thread::Builder::new()
            .name("deskmage-frames".into())
            .spawn(move || run_frames(display, cfg, router, stopping))
            .map_err(|e| PlatformError::Backend(format!("frames thread: {e}")))?;
        Ok(StreamHandle::new(move || {
            stop.set();
            if thread.thread().id() != std::thread::current().id() {
                let _ = thread.join();
            }
        }))
    }

    fn screenshot<'a>(
        &'a self,
        region: Rect,
        mask: &'a SecureFieldMask,
    ) -> PlatformFuture<'a, MaskedFrame> {
        let a11y = self.a11y.clone();
        let mut mask = mask.clone();
        Box::pin(off_thread("deskmage-screenshot", move || {
            // Where secrets show, before and after the pixels are taken:
            // one appearing meanwhile is masked too.
            let before = a11y.secure_rects(region, Vec::new())?;
            let (px, w, h, covered) = grab(region)?;
            let after = a11y.secure_rects(region, Vec::new())?;
            for r in before.into_iter().chain(after) {
                mask.add(r);
            }
            let raw = RawFrame::new(w, h, w as usize * 4, PixelFormat::Bgra8, px, covered)
                .ok_or_else(|| PlatformError::Backend("a malformed screenshot".into()))?;
            Ok(mask.apply(raw))
        }))
    }

    fn reads_text(&self) -> bool {
        true
    }

    fn recognize_text<'a>(&'a self, frame: &'a MaskedFrame) -> PlatformFuture<'a, Vec<OcrText>> {
        let input = OcrInput::of(frame);
        Box::pin(async move { off_thread("deskmage-ocr", move || ocr(input?)).await })
    }
}
