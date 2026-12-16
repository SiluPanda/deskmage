//! Coordinate spaces.
//!
//! * **Global points** — the CoreGraphics / Accessibility convention: one
//!   coordinate space spanning all displays, origin at the top-left of the
//!   primary display, y growing downwards. Displays left of or above the
//!   primary display have negative coordinates.
//! * **Pixels** — backing pixels of one display (`points × scale`), or of one
//!   captured frame (whose own size defines the scale).
//! * **Normalized** — integers `0..=1000` relative to an explicit region. This
//!   is the only coordinate form models ever see (PLAN.md risk register: raw
//!   pixel coordinates dropped grounding accuracy to 6%).

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// A point in global points.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    pub fn distance(self, other: Point) -> f64 {
        (self.x - other.x).hypot(self.y - other.y)
    }

    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }
}

/// A rectangle in global points (origin = top-left corner).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub const fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }

    pub fn max_x(&self) -> f64 {
        self.x + self.w
    }

    pub fn max_y(&self) -> f64 {
        self.y + self.h
    }

    pub fn center(&self) -> Point {
        Point::new(self.x + self.w / 2.0, self.y + self.h / 2.0)
    }

    pub fn is_finite(&self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.w.is_finite() && self.h.is_finite()
    }

    /// True for zero/negative/NaN extents.
    pub fn is_empty(&self) -> bool {
        !(self.w > 0.0 && self.h > 0.0)
    }

    /// Half-open containment: `[x, x+w) × [y, y+h)`.
    pub fn contains(&self, p: Point) -> bool {
        p.x >= self.x && p.x < self.max_x() && p.y >= self.y && p.y < self.max_y()
    }

    pub fn intersection(&self, o: &Rect) -> Option<Rect> {
        let x0 = self.x.max(o.x);
        let y0 = self.y.max(o.y);
        let x1 = self.max_x().min(o.max_x());
        let y1 = self.max_y().min(o.max_y());
        (x1 > x0 && y1 > y0).then(|| Rect::new(x0, y0, x1 - x0, y1 - y0))
    }

    pub fn intersects(&self, o: &Rect) -> bool {
        self.intersection(o).is_some()
    }

    pub fn union(&self, o: &Rect) -> Rect {
        if self.is_empty() {
            return *o;
        }
        if o.is_empty() {
            return *self;
        }
        let x0 = self.x.min(o.x);
        let y0 = self.y.min(o.y);
        let x1 = self.max_x().max(o.max_x());
        let y1 = self.max_y().max(o.max_y());
        Rect::new(x0, y0, x1 - x0, y1 - y0)
    }

    pub fn area(&self) -> f64 {
        if self.is_empty() {
            0.0
        } else {
            self.w * self.h
        }
    }

    /// Grow (positive `d`) or shrink (negative `d`) on every side.
    pub fn outset(&self, d: f64) -> Rect {
        Rect::new(self.x - d, self.y - d, self.w + 2.0 * d, self.h + 2.0 * d)
    }

    pub fn approx_eq(&self, o: &Rect, tol: f64) -> bool {
        (self.x - o.x).abs() <= tol
            && (self.y - o.y).abs() <= tol
            && (self.w - o.w).abs() <= tol
            && (self.h - o.h).abs() <= tol
    }
}

/// An integer pixel rectangle inside one frame or display.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct IRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl IRect {
    pub const fn new(x: u32, y: u32, w: u32, h: u32) -> Self {
        Self { x, y, w, h }
    }

    pub fn max_x(&self) -> u32 {
        self.x.saturating_add(self.w)
    }

    pub fn max_y(&self) -> u32 {
        self.y.saturating_add(self.h)
    }

    pub fn is_empty(&self) -> bool {
        self.w == 0 || self.h == 0
    }

    pub fn area(&self) -> u64 {
        u64::from(self.w) * u64::from(self.h)
    }

    pub fn contains(&self, x: u32, y: u32) -> bool {
        x >= self.x && x < self.max_x() && y >= self.y && y < self.max_y()
    }

    pub fn intersects(&self, o: &IRect) -> bool {
        self.x < o.max_x() && o.x < self.max_x() && self.y < o.max_y() && o.y < self.max_y()
    }

    pub fn union(&self, o: &IRect) -> IRect {
        if self.is_empty() {
            return *o;
        }
        if o.is_empty() {
            return *self;
        }
        let x0 = self.x.min(o.x);
        let y0 = self.y.min(o.y);
        let x1 = self.max_x().max(o.max_x());
        let y1 = self.max_y().max(o.max_y());
        IRect::new(x0, y0, x1 - x0, y1 - y0)
    }

    /// Clip to `[0, w) × [0, h)`.
    pub fn clip(&self, w: u32, h: u32) -> IRect {
        let x0 = self.x.min(w);
        let y0 = self.y.min(h);
        let x1 = self.max_x().min(w);
        let y1 = self.max_y().min(h);
        IRect::new(x0, y0, x1 - x0, y1 - y0)
    }
}

/// One physical display.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct DisplayInfo {
    pub id: u32,
    /// Bounds in global points.
    pub frame: Rect,
    /// Backing scale factor (pixels per point).
    pub scale: f64,
    /// Maximum refresh rate the panel supports.
    pub max_fps: u32,
}

#[derive(Debug, Error, Clone, PartialEq)]
pub enum GeometryError {
    #[error("normalized coordinate {0} out of range 0..=1000")]
    NormOutOfRange(u32),
    #[error("region is empty or non-finite")]
    BadRegion,
}

/// Upper bound of normalized coordinates.
pub const NORM_MAX: u16 = 1000;

/// A point normalized to `0..=1000` on both axes relative to a region.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "NormPointRaw")]
pub struct NormPoint {
    pub x: u16,
    pub y: u16,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NormPointRaw {
    x: u32,
    y: u32,
}

impl TryFrom<NormPointRaw> for NormPoint {
    type Error = GeometryError;
    fn try_from(r: NormPointRaw) -> Result<Self, Self::Error> {
        NormPoint::new(r.x, r.y)
    }
}

impl NormPoint {
    pub fn new(x: u32, y: u32) -> Result<Self, GeometryError> {
        let check = |v: u32| {
            u16::try_from(v)
                .ok()
                .filter(|v| *v <= NORM_MAX)
                .ok_or(GeometryError::NormOutOfRange(v))
        };
        Ok(Self {
            x: check(x)?,
            y: check(y)?,
        })
    }

    /// Map into global points. The region is split into 1001 cells per
    /// axis and `n` maps to the centre of cell `n`: `500` is the exact centre,
    /// `0` and `1000` stay strictly inside the (half-open) region, and the
    /// mapping round-trips exactly through [`NormPoint::from_global`].
    pub fn to_global(self, region: &Rect) -> Result<Point, GeometryError> {
        if region.is_empty() || !region.is_finite() {
            return Err(GeometryError::BadRegion);
        }
        let cells = f64::from(NORM_MAX) + 1.0;
        let map = |n: u16, origin: f64, extent: f64| origin + (f64::from(n) + 0.5) / cells * extent;
        Ok(Point::new(
            map(self.x, region.x, region.w),
            map(self.y, region.y, region.h),
        ))
    }

    /// Inverse of [`NormPoint::to_global`]; `None` if `p` lies outside `region`.
    pub fn from_global(p: Point, region: &Rect) -> Option<Self> {
        if region.is_empty() || !region.is_finite() || !region.contains(p) {
            return None;
        }
        let cells = f64::from(NORM_MAX) + 1.0;
        let f = |v: f64, origin: f64, extent: f64| {
            ((v - origin) / extent * cells)
                .floor()
                .clamp(0.0, f64::from(NORM_MAX)) as u16
        };
        Some(Self {
            x: f(p.x, region.x, region.w),
            y: f(p.y, region.y, region.h),
        })
    }
}

/// The display containing `p`, if any.
pub fn display_at(displays: &[DisplayInfo], p: Point) -> Option<&DisplayInfo> {
    displays.iter().find(|d| d.frame.contains(p))
}

/// Global point → backing pixel of `d` (`None` if outside the display).
pub fn global_to_pixel(p: Point, d: &DisplayInfo) -> Option<(u32, u32)> {
    if !d.frame.contains(p) || d.scale.is_nan() || d.scale <= 0.0 {
        return None;
    }
    let px = ((p.x - d.frame.x) * d.scale).floor();
    let py = ((p.y - d.frame.y) * d.scale).floor();
    Some((px as u32, py as u32))
}

/// Centre of backing pixel `(px, py)` of `d` in global points.
pub fn pixel_to_global(px: u32, py: u32, d: &DisplayInfo) -> Point {
    Point::new(
        d.frame.x + (f64::from(px) + 0.5) / d.scale,
        d.frame.y + (f64::from(py) + 0.5) / d.scale,
    )
}

/// Convert a global-point rect into pixel space of an image that covers
/// `image_region` (global points) with `width × height` pixels. Rounds
/// **outwards** (floor of the origin, ceil of the far edge) so a mask built
/// from the result always fully covers the source rect. Returns `None` if the
/// rect does not overlap the image.
pub fn rect_to_image_pixels(
    r: &Rect,
    image_region: &Rect,
    width: u32,
    height: u32,
) -> Option<IRect> {
    if image_region.is_empty() || !image_region.is_finite() || !r.is_finite() {
        return None;
    }
    let clipped = r.intersection(image_region)?;
    let sx = f64::from(width) / image_region.w;
    let sy = f64::from(height) / image_region.h;
    let x0 = ((clipped.x - image_region.x) * sx).floor().max(0.0);
    let y0 = ((clipped.y - image_region.y) * sy).floor().max(0.0);
    let x1 = ((clipped.max_x() - image_region.x) * sx)
        .ceil()
        .min(f64::from(width));
    let y1 = ((clipped.max_y() - image_region.y) * sy)
        .ceil()
        .min(f64::from(height));
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    Some(IRect::new(
        x0 as u32,
        y0 as u32,
        (x1 - x0) as u32,
        (y1 - y0) as u32,
    ))
}

/// Convert an image pixel rect back to global points.
pub fn image_pixels_to_rect(r: &IRect, image_region: &Rect, width: u32, height: u32) -> Rect {
    let sx = image_region.w / f64::from(width.max(1));
    let sy = image_region.h / f64::from(height.max(1));
    Rect::new(
        image_region.x + f64::from(r.x) * sx,
        image_region.y + f64::from(r.y) * sy,
        f64::from(r.w) * sx,
        f64::from(r.h) * sy,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn displays() -> Vec<DisplayInfo> {
        vec![
            // Built-in Retina panel (primary) at the origin.
            DisplayInfo {
                id: 1,
                frame: Rect::new(0.0, 0.0, 1470.0, 956.0),
                scale: 2.0,
                max_fps: 60,
            },
            // 1x external display to the right, raised 200 pt.
            DisplayInfo {
                id: 2,
                frame: Rect::new(1470.0, -200.0, 2560.0, 1440.0),
                scale: 1.0,
                max_fps: 144,
            },
            // 2x display to the left (negative x).
            DisplayInfo {
                id: 3,
                frame: Rect::new(-1512.0, 0.0, 1512.0, 982.0),
                scale: 2.0,
                max_fps: 120,
            },
        ]
    }

    #[test]
    fn mixed_dpi_mapping_routes_to_correct_display() {
        let ds = displays();
        let p = Point::new(100.25, 50.75);
        let d = display_at(&ds, p).unwrap();
        assert_eq!(d.id, 1);
        assert_eq!(global_to_pixel(p, d), Some((200, 101)));

        let p2 = Point::new(1470.0 + 10.5, -150.0);
        let d2 = display_at(&ds, p2).unwrap();
        assert_eq!(d2.id, 2);
        assert_eq!(global_to_pixel(p2, d2), Some((10, 50)));

        let p3 = Point::new(-1.0, 10.0);
        let d3 = display_at(&ds, p3).unwrap();
        assert_eq!(d3.id, 3);
        assert_eq!(global_to_pixel(p3, d3), Some((3022, 20)));

        // A point in the gap above the primary display belongs to no display.
        assert!(display_at(&ds, Point::new(100.0, -10.0)).is_none());
    }

    #[test]
    fn pixel_round_trip_stays_on_same_pixel() {
        for d in displays() {
            for (px, py) in [(0, 0), (17, 33), (1000, 700)] {
                let g = pixel_to_global(px, py, &d);
                assert_eq!(global_to_pixel(g, &d), Some((px, py)), "display {}", d.id);
            }
        }
    }

    #[test]
    fn norm_rejects_out_of_range_and_bad_regions() {
        assert!(NormPoint::new(1001, 0).is_err());
        assert!(NormPoint::new(0, 70000).is_err());
        assert!(serde_json::from_str::<NormPoint>(r#"{"x":1200,"y":5}"#).is_err());
        assert!(serde_json::from_str::<NormPoint>(r#"{"x":12,"y":5,"z":1}"#).is_err());
        let n = NormPoint::new(1000, 1000).unwrap();
        assert!(n.to_global(&Rect::new(0.0, 0.0, 0.0, 10.0)).is_err());
        let r = Rect::new(10.0, 10.0, 100.0, 50.0);
        assert!(
            r.contains(n.to_global(&r).unwrap()),
            "1000 must stay inside the region"
        );
    }

    #[test]
    fn outward_rounding_covers_fractional_rects() {
        let region = Rect::new(0.0, 0.0, 100.0, 100.0);
        let px = rect_to_image_pixels(&Rect::new(10.2, 10.2, 5.1, 5.1), &region, 200, 200).unwrap();
        assert_eq!(px, IRect::new(20, 20, 11, 11));
        // Clipped to the image.
        let px =
            rect_to_image_pixels(&Rect::new(-5.0, 95.0, 10.0, 10.0), &region, 100, 100).unwrap();
        assert_eq!(px, IRect::new(0, 95, 5, 5));
        assert!(
            rect_to_image_pixels(&Rect::new(200.0, 0.0, 5.0, 5.0), &region, 100, 100).is_none()
        );
    }

    proptest! {
        #[test]
        fn norm_round_trip_is_exact(
            x in 0u32..=1000, y in 0u32..=1000,
            rx in -3000.0f64..3000.0, ry in -3000.0f64..3000.0,
            rw in 10.0f64..5000.0, rh in 10.0f64..5000.0,
        ) {
            let region = Rect::new(rx, ry, rw, rh);
            let n = NormPoint::new(x, y).unwrap();
            let g = n.to_global(&region).unwrap();
            prop_assert!(region.contains(g));
            let back = NormPoint::from_global(g, &region).unwrap();
            prop_assert_eq!(u32::from(back.x), x);
            prop_assert_eq!(u32::from(back.y), y);
        }

        #[test]
        fn image_pixel_rect_always_covers_source(
            x in 0.0f64..90.0, y in 0.0f64..90.0, w in 0.1f64..10.0, h in 0.1f64..10.0,
            img in 50u32..400,
        ) {
            let region = Rect::new(0.0, 0.0, 100.0, 100.0);
            let r = Rect::new(x, y, w, h);
            let px = rect_to_image_pixels(&r, &region, img, img).unwrap();
            let back = image_pixels_to_rect(&px, &region, img, img);
            prop_assert!(back.x <= r.x + 1e-9 && back.y <= r.y + 1e-9);
            prop_assert!(back.max_x() + 1e-9 >= r.max_x().min(100.0));
            prop_assert!(back.max_y() + 1e-9 >= r.max_y().min(100.0));
        }
    }
}
