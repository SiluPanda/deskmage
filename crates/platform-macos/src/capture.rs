//! [`PlatformCapture`] over ScreenCaptureKit, with Apple Vision OCR.
//!
//! * [`MacCapture::start_frames`] streams the GPU's 420v luma plane at the
//!   analysis size straight into [`EventRouter::frame`], with the
//!   compositor's dirty rects as diff hints; idle frames become
//!   [`EventRouter::unchanged_frame`], so a still screen keeps "settling"
//!   without any pixels being copied.
//! * [`MacCapture::screenshot`] is the only way pixels leave this module,
//!   and it returns a [`MaskedFrame`]: the caller's mask plus every secure
//!   text field on screen in the region (found through AX) is blacked out.
//!   If the secure fields cannot be enumerated, no pixels are returned.
//! * Credential-store apps (1Password, Keychain Access, Passwords, …) are
//!   excluded at the compositor: their windows are never captured at all.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use opendive_core::events::EventRouter;
use opendive_core::firewall::CREDENTIAL_STORE_APPS;
use opendive_core::frame::LumaView;
use opendive_core::geometry::{DisplayInfo, IRect, Rect};
use opendive_core::platform::{
    CaptureConfig, OcrText, PlatformCapture, PlatformError, PlatformFuture, PlatformResult,
    StreamHandle,
};
use opendive_core::privacy::{MaskedFrame, PixelFormat, RawFrame, SecureFieldMask};
use serde::Deserialize;

use crate::{ax, ffi, system};

/// Vision's two recognizers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OcrLevel {
    /// No language model; several times faster.
    #[default]
    Fast,
    /// Language-corrected; better on small or stylized text.
    Accurate,
}

/// Screen capture for macOS.
#[derive(Clone, Debug)]
pub struct MacCapture {
    /// Confine capture to one window: no other window's pixels are ever
    /// composited into a frame (tests, "watch only this app").
    window: Option<u32>,
    /// Bundle ids excluded at the compositor, beyond each stream's own.
    exclude: Vec<String>,
    ocr: OcrLevel,
}

impl Default for MacCapture {
    fn default() -> Self {
        Self::new()
    }
}

impl MacCapture {
    /// Whole displays, minus credential-store apps and opendive itself.
    pub fn new() -> Self {
        Self {
            window: None,
            exclude: CREDENTIAL_STORE_APPS
                .iter()
                .map(|s| s.to_string())
                .collect(),
            ocr: OcrLevel::Fast,
        }
    }

    /// Only ever capture `window_id`.
    pub fn window_only(window_id: u32) -> Self {
        Self {
            window: Some(window_id),
            ..Self::new()
        }
    }

    pub fn with_ocr(mut self, level: OcrLevel) -> Self {
        self.ocr = level;
        self
    }
}

fn capture_error((code, message): (String, String)) -> PlatformError {
    match code.as_str() {
        "permission" => PlatformError::PermissionDenied(format!("Screen Recording: {message}")),
        _ => PlatformError::Backend(message),
    }
}

fn merged(a: &[String], b: &[String]) -> Vec<String> {
    let mut v: Vec<String> = a.iter().chain(b).cloned().collect();
    v.sort();
    v.dedup();
    v
}

/// Run blocking bridge work off the async workers.
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> PlatformResult<T> + Send + 'static,
) -> PlatformResult<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| PlatformError::Backend(format!("capture task failed: {e}")))?
}

/// A screenshot of `region` with every secure field blacked out: the
/// caller's `mask` plus each secure text field AX finds on screen there.
fn masked_screenshot(
    window: u32,
    exclude: &[String],
    region: Rect,
    mut mask: SecureFieldMask,
) -> PlatformResult<MaskedFrame> {
    let [x, y, w, h] = ffi::capture_clip_region([region.x, region.y, region.w, region.h])
        .ok_or_else(|| PlatformError::NotFound("the region is not on any display".into()))?;
    let region = Rect::new(x, y, w, h);
    // Enumerate secure fields first: without them, no pixels at all.
    let secure = ax::secure_field_rects(region, (window != 0).then_some(window))?;
    let px =
        ffi::capture_screenshot(0, window, [x, y, w, h], 0.0, exclude).map_err(capture_error)?;
    for r in secure {
        mask.add(r);
    }
    let raw = RawFrame::new(
        px.width,
        px.height,
        px.stride,
        PixelFormat::Bgra8,
        px.data,
        region,
    )
    .ok_or_else(|| PlatformError::Backend("the capture returned a malformed image".into()))?;
    Ok(mask.apply(raw))
}

#[derive(Debug, Deserialize)]
struct OcrJson {
    text: String,
    confidence: f32,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

#[derive(Debug, Deserialize)]
struct ErrJson {
    error: ErrBody,
}

#[derive(Debug, Deserialize)]
struct ErrBody {
    message: String,
}

/// Recognize text in a masked frame; boxes in global points.
pub fn recognize(frame: &MaskedFrame, level: OcrLevel) -> PlatformResult<Vec<OcrText>> {
    let gray = frame.format() == PixelFormat::Luma8;
    let bytes = ffi::ocr_recognize(
        frame.pixels(),
        frame.width(),
        frame.height(),
        frame.stride(),
        gray,
        level == OcrLevel::Fast,
    )
    .ok_or_else(|| PlatformError::Backend("OCR was given a malformed frame".into()))?;
    if let Ok(e) = serde_json::from_slice::<ErrJson>(&bytes) {
        return Err(PlatformError::Backend(e.error.message));
    }
    let found: Vec<OcrJson> = serde_json::from_slice(&bytes)
        .map_err(|e| PlatformError::Backend(format!("bad OCR reply: {e}")))?;
    let r = frame.region();
    Ok(found
        .into_iter()
        .map(|o| OcrText {
            text: o.text,
            confidence: o.confidence,
            frame: Rect::new(r.x + o.x * r.w, r.y + o.y * r.h, o.w * r.w, o.h * r.h),
        })
        .collect())
}

impl PlatformCapture for MacCapture {
    fn displays(&self) -> PlatformResult<Vec<DisplayInfo>> {
        system::displays()
    }

    fn start_frames(
        &self,
        cfg: CaptureConfig,
        router: Arc<EventRouter>,
    ) -> PlatformResult<StreamHandle> {
        let window = cfg.window_id.or(self.window).unwrap_or(0);
        let exclude = merged(&cfg.exclude_bundle_ids, &self.exclude);
        // Frames that arrive before the region is known are dropped.
        let region: Arc<Mutex<Option<Rect>>> = Arc::new(Mutex::new(None));
        let seq = AtomicU64::new(1);
        let mut hints: Vec<IRect> = Vec::new();
        let frame_region = region.clone();
        let handler: ffi::FrameHandler = Box::new(move |f| match f {
            ffi::CaptureFrame::Luma {
                data,
                width,
                height,
                stride,
                dirty,
            } => {
                let Some(region) = *frame_region.lock().unwrap_or_else(|e| e.into_inner()) else {
                    return;
                };
                let hinted = dirty.map(|d| {
                    hints.clear();
                    hints.extend(d.iter().filter_map(|r| {
                        Some(IRect::new(
                            u32::try_from(r[0]).ok()?,
                            u32::try_from(r[1]).ok()?,
                            u32::try_from(r[2]).ok()?,
                            u32::try_from(r[3]).ok()?,
                        ))
                    }));
                    &hints[..]
                });
                router.frame(&LumaView {
                    width,
                    height,
                    stride,
                    data,
                    seq: seq.fetch_add(1, Ordering::Relaxed),
                    region,
                    hints: hinted,
                });
            }
            ffi::CaptureFrame::Unchanged => {
                router.unchanged_frame(seq.fetch_add(1, Ordering::Relaxed));
            }
            ffi::CaptureFrame::Stopped => {}
        });
        let (stream, [x, y, w, h]) = ffi::capture_start(
            cfg.display_id.unwrap_or(0),
            window,
            i32::try_from(cfg.analysis_width).unwrap_or(256),
            i32::try_from(cfg.max_fps).unwrap_or(30),
            &exclude,
            handler,
        )
        .map_err(capture_error)?;
        *region.lock().unwrap_or_else(|e| e.into_inner()) = Some(Rect::new(x, y, w, h));
        Ok(StreamHandle::new(move || drop(stream)))
    }

    fn screenshot<'a>(
        &'a self,
        region: Rect,
        mask: &'a SecureFieldMask,
    ) -> PlatformFuture<'a, MaskedFrame> {
        let (window, exclude, mask) =
            (self.window.unwrap_or(0), self.exclude.clone(), mask.clone());
        Box::pin(blocking(move || {
            masked_screenshot(window, &exclude, region, mask)
        }))
    }

    fn recognize_text<'a>(&'a self, frame: &'a MaskedFrame) -> PlatformFuture<'a, Vec<OcrText>> {
        let level = self.ocr;
        // Vision blocks for milliseconds: run it on the blocking pool, on a
        // copy (the pixels are already masked).
        let copy = frame.clone();
        Box::pin(blocking(move || recognize(&copy, level)))
    }
}
