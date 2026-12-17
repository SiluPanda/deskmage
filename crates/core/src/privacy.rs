//! Privacy masking enforced by the type system.
//!
//! Pixels may leave the capture layer (to a vision model, to OCR, to disk,
//! to a debug dump) only as a [`MaskedFrame`], and the only constructor of a
//! `MaskedFrame` is [`SecureFieldMask::apply`]. Platform capture APIs that
//! return pixels return `MaskedFrame`, so forgetting to mask is a compile
//! error rather than a privacy incident.
//!
//! [`MaskedFrame::to_jpeg`] is how pixels reach a model: scaled down and
//! encoded, from a frame that is already masked.
//!
//! Masked regions: every secure text field in the current snapshot (AX
//! `AXSecureTextField`, CDP `input[type=password]`) plus caller-supplied
//! rects (e.g. password-manager windows when they cannot be excluded at the
//! compositor), each padded outward and rounded outward to whole pixels.

use crate::firewall::CREDENTIAL_STORE_APPS;
use crate::geometry::{IRect, Rect, rect_to_image_pixels};
use crate::snapshot::{RawSnapshot, Role, Snapshot};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelFormat {
    Bgra8,
    Luma8,
}

impl PixelFormat {
    pub fn bytes_per_pixel(self) -> usize {
        match self {
            PixelFormat::Bgra8 => 4,
            PixelFormat::Luma8 => 1,
        }
    }
}

/// Unmasked pixels straight from capture. Deliberately not `Clone` and
/// without public pixel accessors.
#[derive(Debug)]
pub struct RawFrame {
    width: u32,
    height: u32,
    stride: usize,
    format: PixelFormat,
    data: Vec<u8>,
    region: Rect,
}

impl RawFrame {
    /// `region` is the global-point rectangle the frame covers.
    pub fn new(
        width: u32,
        height: u32,
        stride: usize,
        format: PixelFormat,
        data: Vec<u8>,
        region: Rect,
    ) -> Option<Self> {
        // The bytes the last row ends at: a stride or height whose product
        // does not fit in memory describes no buffer that could hold it.
        let row = (width as usize).checked_mul(format.bytes_per_pixel());
        let end = row.and_then(|row| {
            stride
                .checked_mul((height as usize).checked_sub(1)?)?
                .checked_add(row)
        });
        let ok = width > 0
            && height > 0
            && row.is_some_and(|row| stride >= row)
            && end.is_some_and(|end| data.len() >= end);
        ok.then_some(Self {
            width,
            height,
            stride,
            format,
            data,
            region,
        })
    }
}

/// Pixels that have been through [`SecureFieldMask::apply`].
#[derive(Debug)]
pub struct MaskedFrame {
    frame: RawFrame,
    masked: Vec<IRect>,
}

/// Copying masked pixels is safe (unlike [`RawFrame`], which has no
/// `Clone`): the copy is as masked as the original.
impl Clone for MaskedFrame {
    fn clone(&self) -> Self {
        let f = &self.frame;
        Self {
            frame: RawFrame {
                width: f.width,
                height: f.height,
                stride: f.stride,
                format: f.format,
                data: f.data.clone(),
                region: f.region,
            },
            masked: self.masked.clone(),
        }
    }
}

impl MaskedFrame {
    pub fn width(&self) -> u32 {
        self.frame.width
    }
    pub fn height(&self) -> u32 {
        self.frame.height
    }
    pub fn stride(&self) -> usize {
        self.frame.stride
    }
    pub fn format(&self) -> PixelFormat {
        self.frame.format
    }
    pub fn region(&self) -> Rect {
        self.frame.region
    }
    pub fn pixels(&self) -> &[u8] {
        &self.frame.data
    }
    /// Pixel rects that were blacked out.
    pub fn masked_rects(&self) -> &[IRect] {
        &self.masked
    }

    pub fn pixel(&self, x: u32, y: u32) -> &[u8] {
        let bpp = self.frame.format.bytes_per_pixel();
        let o = y as usize * self.frame.stride + x as usize * bpp;
        &self.frame.data[o..o + bpp]
    }

    /// Region-of-interest crop; the result is still masked.
    pub fn crop(&self, r: IRect) -> Option<MaskedFrame> {
        let r = r.clip(self.width(), self.height());
        if r.is_empty() {
            return None;
        }
        let bpp = self.frame.format.bytes_per_pixel();
        let row = r.w as usize * bpp;
        let mut data = Vec::with_capacity(row * r.h as usize);
        for y in r.y..r.max_y() {
            let o = y as usize * self.frame.stride + r.x as usize * bpp;
            data.extend_from_slice(&self.frame.data[o..o + row]);
        }
        let reg = self.frame.region;
        let sx = reg.w / f64::from(self.width());
        let sy = reg.h / f64::from(self.height());
        let region = Rect::new(
            reg.x + f64::from(r.x) * sx,
            reg.y + f64::from(r.y) * sy,
            f64::from(r.w) * sx,
            f64::from(r.h) * sy,
        );
        let masked = self
            .masked
            .iter()
            .filter(|m| m.intersects(&r))
            .map(|m| {
                let x0 = m.x.max(r.x);
                let y0 = m.y.max(r.y);
                IRect::new(
                    x0 - r.x,
                    y0 - r.y,
                    m.max_x().min(r.max_x()) - x0,
                    m.max_y().min(r.max_y()) - y0,
                )
            })
            .collect();
        Some(MaskedFrame {
            frame: RawFrame {
                width: r.w,
                height: r.h,
                stride: row,
                format: self.frame.format,
                data,
                region,
            },
            masked,
        })
    }
}

/// Why a frame could not be encoded.
#[derive(Debug, thiserror::Error)]
#[error("encoding the screenshot: {0}")]
pub struct JpegError(String);

impl MaskedFrame {
    /// The frame as a baseline JPEG for a model, scaled down by area
    /// averaging so that neither side exceeds `max_side` pixels (never
    /// scaled up). `quality` is 1–100. Masked regions were blacked out
    /// before any of this, so scaling and compression only ever see black
    /// there.
    pub fn to_jpeg(&self, max_side: u32, quality: u8) -> Result<Vec<u8>, JpegError> {
        let (w, h) = (self.width(), self.height());
        let max_side = max_side.clamp(1, u32::from(u16::MAX));
        let long = w.max(h);
        let (ow, oh) = if long <= max_side {
            (w, h)
        } else {
            let scale = |v: u32| {
                ((u64::from(v) * u64::from(max_side)).div_ceil(u64::from(long)) as u32).max(1)
            };
            (scale(w), scale(h))
        };
        let (channels, color) = match self.format() {
            PixelFormat::Bgra8 => (3, jpeg_encoder::ColorType::Rgb),
            PixelFormat::Luma8 => (1, jpeg_encoder::ColorType::Luma),
        };
        let bpp = self.format().bytes_per_pixel();
        let mut out = Vec::with_capacity(ow as usize * oh as usize * channels);
        let mut sum = [0u64; 3];
        for oy in 0..oh {
            // Each output pixel averages the source pixels whose bins it
            // covers: exact area averaging on whole-pixel bin edges.
            let y0 = (u64::from(oy) * u64::from(h) / u64::from(oh)) as usize;
            let y1 = ((u64::from(oy + 1) * u64::from(h) / u64::from(oh)) as usize).max(y0 + 1);
            for ox in 0..ow {
                let x0 = (u64::from(ox) * u64::from(w) / u64::from(ow)) as usize;
                let x1 = ((u64::from(ox + 1) * u64::from(w) / u64::from(ow)) as usize).max(x0 + 1);
                sum.fill(0);
                for y in y0..y1 {
                    let row = &self.frame.data[y * self.frame.stride..];
                    for x in x0..x1 {
                        let p = &row[x * bpp..x * bpp + bpp];
                        match self.format() {
                            // BGRA in, RGB out.
                            PixelFormat::Bgra8 => {
                                sum[0] += u64::from(p[2]);
                                sum[1] += u64::from(p[1]);
                                sum[2] += u64::from(p[0]);
                            }
                            PixelFormat::Luma8 => sum[0] += u64::from(p[0]),
                        }
                    }
                }
                let n = ((y1 - y0) * (x1 - x0)) as u64;
                for s in &sum[..channels] {
                    out.push(((s + n / 2) / n) as u8);
                }
            }
        }
        let mut jpeg = Vec::new();
        jpeg_encoder::Encoder::new(&mut jpeg, quality.clamp(1, 100))
            .encode(&out, ow as u16, oh as u16, color)
            .map_err(|e| JpegError(e.to_string()))?;
        Ok(jpeg)
    }
}

/// Rects (global points) that must never leave the capture layer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SecureFieldMask {
    rects: Vec<Rect>,
    pad: f64,
}

impl SecureFieldMask {
    pub const DEFAULT_PAD_PT: f64 = 2.0;

    pub fn new() -> Self {
        Self {
            rects: Vec::new(),
            pad: Self::DEFAULT_PAD_PT,
        }
    }

    pub fn with_pad(pad: f64) -> Self {
        Self {
            rects: Vec::new(),
            pad: pad.max(0.0),
        }
    }

    pub fn add(&mut self, r: Rect) {
        if r.is_finite() && !r.is_empty() {
            self.rects.push(r);
        }
    }

    /// Every secure element of the snapshot.
    pub fn from_snapshot(s: &Snapshot) -> Self {
        let mut m = Self::new();
        for e in s.elements.iter().filter(|e| e.is_secure()) {
            m.add(e.frame);
        }
        m
    }

    /// Every secure element of a fresh, not yet installed observation.
    pub fn from_raw(parts: &[RawSnapshot]) -> Self {
        let mut m = Self::new();
        for p in parts {
            for e in p
                .elements
                .iter()
                .filter(|e| e.secure || e.role == Role::SecureTextField)
            {
                m.add(e.frame);
            }
        }
        m
    }

    /// Both masks' rects.
    pub fn union(mut self, other: &SecureFieldMask) -> Self {
        for r in &other.rects {
            self.add(*r);
        }
        self
    }

    pub fn rects(&self) -> &[Rect] {
        &self.rects
    }

    pub fn is_empty(&self) -> bool {
        self.rects.is_empty()
    }

    /// Black out every masked rect (padded, rounded outward) and seal.
    pub fn apply(&self, mut frame: RawFrame) -> MaskedFrame {
        let bpp = frame.format.bytes_per_pixel();
        let mut masked = Vec::new();
        for r in &self.rects {
            let Some(px) = rect_to_image_pixels(
                &r.outset(self.pad),
                &frame.region,
                frame.width,
                frame.height,
            ) else {
                continue;
            };
            for y in px.y..px.max_y() {
                let row =
                    &mut frame.data[y as usize * frame.stride..][..frame.width as usize * bpp];
                let span = &mut row[px.x as usize * bpp..px.max_x() as usize * bpp];
                match frame.format {
                    PixelFormat::Luma8 => span.fill(0),
                    PixelFormat::Bgra8 => {
                        for p in span.as_chunks_mut::<4>().0 {
                            p.copy_from_slice(&[0, 0, 0, 255]);
                        }
                    }
                }
            }
            masked.push(px);
        }
        MaskedFrame { frame, masked }
    }
}

/// Apps whose windows must be excluded from capture entirely.
pub fn is_password_manager(bundle_id: &str) -> bool {
    CREDENTIAL_STORE_APPS
        .iter()
        .any(|b| b.eq_ignore_ascii_case(bundle_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn dimensions_whose_byte_count_overflows_are_refused() {
        let region = Rect::new(0.0, 0.0, 1.0, 1.0);
        // stride × (height − 1) + row wrapped to a tiny length that an
        // 8-byte buffer seemed to cover.
        assert!(
            RawFrame::new(
                1,
                3,
                usize::MAX / 2 + 1,
                PixelFormat::Luma8,
                vec![0; 8],
                region
            )
            .is_none()
        );
        assert!(RawFrame::new(2, 2, usize::MAX, PixelFormat::Bgra8, vec![0; 8], region).is_none());
        assert!(
            RawFrame::new(
                u32::MAX,
                1,
                usize::MAX,
                PixelFormat::Bgra8,
                vec![0; 8],
                region
            )
            .is_none()
        );
        // An honest frame still fits.
        assert!(RawFrame::new(2, 2, 8, PixelFormat::Bgra8, vec![0; 16], region).is_some());
        assert!(RawFrame::new(2, 2, 8, PixelFormat::Bgra8, vec![0; 15], region).is_none());
    }

    fn frame(w: u32, h: u32, format: PixelFormat, region: Rect) -> RawFrame {
        let bpp = format.bytes_per_pixel();
        RawFrame::new(
            w,
            h,
            w as usize * bpp,
            format,
            vec![200u8; (w * h) as usize * bpp],
            region,
        )
        .unwrap()
    }

    fn decode(jpeg: &[u8]) -> (jpeg_decoder::ImageInfo, Vec<u8>) {
        let mut d = jpeg_decoder::Decoder::new(jpeg);
        let px = d.decode().expect("a valid JPEG");
        (d.info().unwrap(), px)
    }

    #[test]
    fn a_jpeg_is_scaled_down_in_color_order_with_the_mask_still_black() {
        // A Retina frame of the 100×60 pt region: 2× pixels, BGRA
        // orange, with a secure field at 40,20 (20×10 pt).
        let (w, h) = (200u32, 120u32);
        let mut data = Vec::new();
        for _ in 0..w * h {
            data.extend_from_slice(&[10, 100, 230, 255]);
        }
        let raw = RawFrame::new(
            w,
            h,
            w as usize * 4,
            PixelFormat::Bgra8,
            data,
            Rect::new(0.0, 0.0, 100.0, 60.0),
        )
        .unwrap();
        let mut m = SecureFieldMask::with_pad(0.0);
        m.add(Rect::new(40.0, 20.0, 20.0, 10.0));
        let f = m.apply(raw);
        let (info, px) = decode(&f.to_jpeg(100, 90).unwrap());
        assert_eq!((info.width, info.height), (100, 60), "the long side fits");
        let at = |x: usize, y: usize| &px[(y * 100 + x) * 3..(y * 100 + x) * 3 + 3];
        let near = |p: &[u8], want: [u8; 3]| p.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 12);
        assert!(
            near(at(10, 10), [230, 100, 10]),
            "RGB order: {:?}",
            at(10, 10)
        );
        // The secure field (scaled to 40..60 × 20..30) is black inside.
        for (x, y) in [(44, 22), (50, 25), (55, 27)] {
            assert!(
                near(at(x, y), [0, 0, 0]),
                "masked at {x},{y}: {:?}",
                at(x, y)
            );
        }
        // A small frame is never scaled up; gray stays gray.
        let small = SecureFieldMask::new().apply(frame(
            30,
            20,
            PixelFormat::Luma8,
            Rect::new(0.0, 0.0, 30.0, 20.0),
        ));
        let (info, px) = decode(&small.to_jpeg(1024, 80).unwrap());
        assert_eq!((info.width, info.height), (30, 20));
        assert_eq!(info.pixel_format, jpeg_decoder::PixelFormat::L8);
        assert!(px.iter().all(|&v| v.abs_diff(200) <= 4));
    }

    #[test]
    fn masks_bgra_and_reports_rects() {
        let mut m = SecureFieldMask::with_pad(0.0);
        m.add(Rect::new(10.0, 10.0, 5.0, 5.0));
        // 2x scale: 100 pt region in 200 px.
        let f = m.apply(frame(
            200,
            200,
            PixelFormat::Bgra8,
            Rect::new(0.0, 0.0, 100.0, 100.0),
        ));
        assert_eq!(f.masked_rects(), &[IRect::new(20, 20, 10, 10)]);
        assert_eq!(f.pixel(25, 25), &[0, 0, 0, 255]);
        assert_eq!(f.pixel(19, 25), &[200, 200, 200, 200]);
        assert_eq!(f.pixel(30, 25), &[200, 200, 200, 200]);
    }

    #[test]
    fn crop_stays_masked() {
        let mut m = SecureFieldMask::with_pad(0.0);
        m.add(Rect::new(40.0, 40.0, 20.0, 10.0));
        let f = m.apply(frame(
            100,
            100,
            PixelFormat::Luma8,
            Rect::new(0.0, 0.0, 100.0, 100.0),
        ));
        let c = f.crop(IRect::new(30, 30, 40, 40)).unwrap();
        assert_eq!(c.region(), Rect::new(30.0, 30.0, 40.0, 40.0));
        assert_eq!(c.masked_rects(), &[IRect::new(10, 10, 20, 10)]);
        assert_eq!(c.pixel(15, 15), &[0]);
        assert_eq!(c.pixel(5, 5), &[200]);
    }

    #[test]
    fn rejects_malformed_buffers() {
        assert!(
            RawFrame::new(
                10,
                10,
                5,
                PixelFormat::Luma8,
                vec![0; 100],
                Rect::new(0.0, 0.0, 10.0, 10.0)
            )
            .is_none()
        );
        assert!(
            RawFrame::new(
                10,
                10,
                10,
                PixelFormat::Bgra8,
                vec![0; 100],
                Rect::new(0.0, 0.0, 10.0, 10.0)
            )
            .is_none()
        );
    }

    proptest! {
        /// Every pixel whose centre lies in a secure rect is black, for any
        /// rects, scale and region offset; pixels well outside are untouched.
        #[test]
        fn no_secure_pixel_survives(
            rects in proptest::collection::vec((0.0f64..90.0, 0.0f64..60.0, 0.5f64..30.0, 0.5f64..20.0), 1..6),
            scale in prop::sample::select(vec![0.5f64, 1.0, 2.0, 3.0]),
            ox in -500.0f64..500.0, oy in -500.0f64..500.0,
        ) {
            let region = Rect::new(ox, oy, 100.0, 80.0);
            let (w, h) = ((100.0 * scale) as u32, (80.0 * scale) as u32);
            let mut m = SecureFieldMask::new();
            let rs: Vec<Rect> = rects.iter().map(|(x, y, rw, rh)| Rect::new(ox + x, oy + y, *rw, *rh)).collect();
            for r in &rs { m.add(*r); }
            let f = m.apply(frame(w, h, PixelFormat::Luma8, region));
            for py in 0..h {
                for px in 0..w {
                    let c = crate::geometry::Point::new(ox + (f64::from(px) + 0.5) / scale, oy + (f64::from(py) + 0.5) / scale);
                    let inside = rs.iter().any(|r| r.contains(c));
                    let far = rs.iter().all(|r| !r.outset(SecureFieldMask::DEFAULT_PAD_PT + 2.0 / scale).contains(c));
                    let v = f.pixel(px, py)[0];
                    if inside { prop_assert_eq!(v, 0, "secure pixel ({}, {}) leaked", px, py); }
                    if far { prop_assert_eq!(v, 200, "pixel ({}, {}) needlessly masked", px, py); }
                }
            }
        }
    }
}
