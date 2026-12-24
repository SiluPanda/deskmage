//! Screen arithmetic for Windows.
//!
//! deskmage runs per-monitor DPI aware (v2), so every coordinate Windows
//! gives it (UI Automation rectangles, the cursor, the hooks, Desktop
//! Duplication) is in physical pixels of the virtual desktop. Those are
//! deskmage's global points here, as on X11: one point is one pixel on
//! every monitor. Each monitor's DPI only scales what deskmage draws (the
//! overlay), so its text is as large as the apps' around it.

use deskmage_core::geometry::{IRect, Point, Rect};
use deskmage_core::platform::OverlayCommand;

/// The virtual desktop: every monitor's union, in physical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VirtualDesktop {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

impl VirtualDesktop {
    /// `SendInput`'s absolute coordinates for a point: 0..=65535 across
    /// the virtual desktop (`MOUSEEVENTF_VIRTUALDESK`), each pixel's
    /// centre landing back on that pixel.
    pub fn normalize(&self, at: Point) -> (i32, i32) {
        let axis = |v: f64, origin: i32, len: i32| {
            if len <= 1 {
                return 0;
            }
            let n = ((v - f64::from(origin)).floor() + 0.5) * 65536.0 / f64::from(len);
            n.clamp(0.0, 65535.0) as i32
        };
        (
            axis(at.x, self.left, self.width),
            axis(at.y, self.top, self.height),
        )
    }

    /// The pixel Windows moves the pointer to for absolute coordinates
    /// (its own mapping: `n * len / 65536`).
    pub fn denormalize(&self, (nx, ny): (i32, i32)) -> (i32, i32) {
        let axis =
            |n: i32, origin: i32, len: i32| origin + (i64::from(n) * i64::from(len) / 65536) as i32;
        (
            axis(nx, self.left, self.width),
            axis(ny, self.top, self.height),
        )
    }
}

/// A rectangle from its edges (a Windows `RECT`'s), in f64: no
/// coordinate, however wild (an app's `CW_USEDEFAULT`, `i32::MIN`), wraps
/// its size around; inverted edges make an empty one.
pub fn rect_from_edges(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
    let (l, t) = (f64::from(left), f64::from(top));
    Rect::new(
        l,
        t,
        (f64::from(right) - l).max(0.0),
        (f64::from(bottom) - t).max(0.0),
    )
}

/// A monitor's scale: its DPI over the 96 that is 100 percent.
pub fn dpi_scale(dpi: u32) -> f64 {
    if dpi == 0 { 1.0 } else { f64::from(dpi) / 96.0 }
}

/// The analysis frame's size: the long side `analysis` pixels (never more
/// than the screen's own), the aspect kept.
pub fn analysis_size(width: u32, height: u32, analysis: u32) -> (u32, u32) {
    let long = width.max(height).max(1);
    let target = analysis.clamp(1, long);
    let scale = f64::from(target) / f64::from(long);
    (
        ((f64::from(width) * scale).round() as u32).max(1),
        ((f64::from(height) * scale).round() as u32).max(1),
    )
}

/// The mip level the GPU reduces the screen to before the last step on
/// the CPU: the smallest at least as large as the analysis frame. Each
/// level halves both sides, every pixel counting.
pub fn mip_level(width: u32, height: u32, tw: u32, th: u32) -> u32 {
    let mut level = 0;
    while (width >> (level + 1)) >= tw.max(1) && (height >> (level + 1)) >= th.max(1) {
        level += 1;
    }
    level
}

/// How many mip levels a `width` × `height` texture has.
pub fn mip_count(width: u32, height: u32) -> u32 {
    32 - width.max(height).max(1).leading_zeros()
}

/// BGRA pixels to luma (BT.601) at `tw` × `th`, each output pixel the
/// average of the source pixels it covers.
pub fn luma_box(bgra: &[u8], width: u32, height: u32, stride: usize, tw: u32, th: u32) -> Vec<u8> {
    let (w, h) = (width as usize, height as usize);
    let (tw, th) = (tw.max(1) as usize, th.max(1) as usize);
    let mut out = Vec::with_capacity(tw * th);
    for ty in 0..th {
        let (y0, y1) = (ty * h / th, ((ty + 1) * h / th).max(ty * h / th + 1).min(h));
        for tx in 0..tw {
            let (x0, x1) = (tx * w / tw, ((tx + 1) * w / tw).max(tx * w / tw + 1).min(w));
            let (mut sum, mut n) = (0u64, 0u64);
            for y in y0..y1 {
                let row = &bgra[y * stride..];
                for x in x0..x1 {
                    let p = &row[x * 4..x * 4 + 3];
                    sum += u64::from(
                        (29 * u32::from(p[0]) + 150 * u32::from(p[1]) + 77 * u32::from(p[2]) + 128)
                            >> 8,
                    );
                    n += 1;
                }
            }
            out.push((sum.checked_div(n).unwrap_or(0)) as u8);
        }
    }
    out
}

/// Desktop Duplication's dirty rectangles (left, top, right, bottom, in
/// the output's pixels) as hints in the analysis frame's pixels, rounded
/// outward.
pub fn scale_hints(dirty: &[(i32, i32, i32, i32)], from: (u32, u32), to: (u32, u32)) -> Vec<IRect> {
    let (sx, sy) = (
        f64::from(to.0) / f64::from(from.0.max(1)),
        f64::from(to.1) / f64::from(from.1.max(1)),
    );
    dirty
        .iter()
        .filter(|&&(l, t, r, b)| r > l && b > t)
        .filter_map(|&(l, t, r, b)| {
            let x0 = (f64::from(l) * sx).floor().max(0.0) as i32;
            let y0 = (f64::from(t) * sy).floor().max(0.0) as i32;
            let x1 = ((f64::from(r) * sx).ceil() as i32).min(to.0 as i32);
            let y1 = ((f64::from(b) * sy).ceil() as i32).min(to.1 as i32);
            (x1 > x0 && y1 > y0)
                .then(|| IRect::new(x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32))
        })
        .collect()
}

/// A display's id: the number Windows gives it (`\\.\DISPLAY2` is 2),
/// or its place in the list (from 1) for a name without one.
pub fn display_id(device: &str, index: usize) -> u32 {
    let digits: String = device
        .chars()
        .rev()
        .take_while(char::is_ascii_digit)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    digits
        .parse()
        .ok()
        .filter(|n| *n > 0)
        .unwrap_or(index as u32 + 1)
}

/// How Desktop Duplication's image is turned (`DXGI_MODE_ROTATION`): the
/// desktop is the image rotated this way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rotation {
    None,
    Clockwise90,
    Half,
    Clockwise270,
}

impl Rotation {
    pub fn from_dxgi(r: i32) -> Rotation {
        match r {
            2 => Rotation::Clockwise90,
            3 => Rotation::Half,
            4 => Rotation::Clockwise270,
            _ => Rotation::None,
        }
    }
}

/// A `w` × `h` luma image turned the way `r` says; the new size with it.
pub fn rotate(luma: &[u8], w: u32, h: u32, r: Rotation) -> (Vec<u8>, u32, u32) {
    let (w, h) = (w as usize, h as usize);
    let at = |x: usize, y: usize| luma[y * w + x];
    match r {
        Rotation::None => (luma.to_vec(), w as u32, h as u32),
        Rotation::Half => (
            (0..h)
                .flat_map(|y| (0..w).map(move |x| (x, y)))
                .map(|(x, y)| at(w - 1 - x, h - 1 - y))
                .collect(),
            w as u32,
            h as u32,
        ),
        // The image's left column, bottom to top, is the desktop's top row.
        Rotation::Clockwise90 => (
            (0..w)
                .flat_map(|y| (0..h).map(move |x| (x, y)))
                .map(|(x, y)| at(y, h - 1 - x))
                .collect(),
            h as u32,
            w as u32,
        ),
        Rotation::Clockwise270 => (
            (0..w)
                .flat_map(|y| (0..h).map(move |x| (x, y)))
                .map(|(x, y)| at(w - 1 - y, x))
                .collect(),
            h as u32,
            w as u32,
        ),
    }
}

/// The overlay's drawing space: physical pixels of the virtual desktop
/// seen at one monitor's scale, so the overlay's layout (in points of
/// 1/96 inch) is as large as the apps' text.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OverlaySpace {
    /// The virtual desktop's origin, in physical pixels.
    pub origin: Point,
    pub scale: f64,
}

impl OverlaySpace {
    /// A global rect (physical pixels) in the overlay's points.
    pub fn to_scene(&self, r: Rect) -> Rect {
        Rect::new(
            (r.x - self.origin.x) / self.scale,
            (r.y - self.origin.y) / self.scale,
            r.w / self.scale,
            r.h / self.scale,
        )
    }

    pub fn point_to_scene(&self, p: Point) -> Point {
        Point::new(
            (p.x - self.origin.x) / self.scale,
            (p.y - self.origin.y) / self.scale,
        )
    }

    /// A command's coordinates (global physical pixels) in the overlay's
    /// points.
    pub fn command(&self, cmd: OverlayCommand) -> OverlayCommand {
        match cmd {
            OverlayCommand::Cursor { at, visible } => OverlayCommand::Cursor {
                at: self.point_to_scene(at),
                visible,
            },
            OverlayCommand::Highlight { id, rect, label } => OverlayCommand::Highlight {
                id,
                rect: self.to_scene(rect),
                label,
            },
            OverlayCommand::Review {
                card: Some(mut card),
            } => {
                card.target = card.target.map(|t| self.to_scene(t));
                OverlayCommand::Review { card: Some(card) }
            }
            other => other,
        }
    }

    /// An overlay rect back in global physical pixels.
    pub fn to_screen(&self, r: Rect) -> Rect {
        Rect::new(
            r.x * self.scale + self.origin.x,
            r.y * self.scale + self.origin.y,
            r.w * self.scale,
            r.h * self.scale,
        )
    }
}

/// Premultiplied RGBA (what the renderer draws) to premultiplied BGRA
/// (what a layered window shows), in place.
pub fn rgba_to_bgra(pixels: &mut [u8]) {
    for p in pixels.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rect_of_any_edges_has_its_true_size() {
        let r = rect_from_edges(i32::MIN, 0, 100, 10);
        assert_eq!(r.w, 100.0 + 2_147_483_648.0);
        assert_eq!(r.h, 10.0);
        let r = rect_from_edges(-10, i32::MIN, i32::MAX, i32::MAX);
        assert_eq!((r.w, r.h), (f64::from(i32::MAX) + 10.0, 4_294_967_295.0));
        // Inverted: empty.
        let r = rect_from_edges(100, 100, 0, 50);
        assert!(r.is_empty() && r.w == 0.0 && r.h == 0.0);
        assert_eq!(
            rect_from_edges(10, 20, 30, 60),
            Rect::new(10.0, 20.0, 20.0, 40.0)
        );
    }

    #[test]
    fn absolute_coordinates_land_on_the_pixel_they_name() {
        let desk = VirtualDesktop {
            left: -1920,
            top: 0,
            width: 1920 + 2560,
            height: 1440,
        };
        for (x, y) in [
            (-1920, 0),
            (-1, 700),
            (0, 0),
            (1279, 1439),
            (2559, 1439),
            (3, 4),
        ] {
            let n = desk.normalize(Point::new(f64::from(x), f64::from(y)));
            assert!(
                (0..=65535).contains(&n.0) && (0..=65535).contains(&n.1),
                "{n:?}"
            );
            assert_eq!(desk.denormalize(n), (x, y), "({x}, {y})");
        }
        // Off the desktop: clamped to its edge.
        assert_eq!(desk.normalize(Point::new(-5000.0, -5.0)), (0, 0));
        assert_eq!(desk.normalize(Point::new(9e9, 9e9)), (65535, 65535));
    }

    #[test]
    fn dpi_is_a_scale_over_96() {
        assert_eq!(dpi_scale(96), 1.0);
        assert_eq!(dpi_scale(144), 1.5);
        assert_eq!(dpi_scale(192), 2.0);
        assert_eq!(dpi_scale(0), 1.0);
    }

    #[test]
    fn frames_are_reduced_by_halves_then_to_the_analysis_size() {
        assert_eq!(analysis_size(3840, 2160, 256), (256, 144));
        assert_eq!(analysis_size(1080, 1920, 256), (144, 256));
        assert_eq!(analysis_size(200, 100, 256), (200, 100));
        // 3840 → 1920 → 960 → 480 → 240: 480 is the last at least 256.
        assert_eq!(mip_level(3840, 2160, 256, 144), 3);
        assert_eq!(mip_level(1920, 1080, 256, 144), 2);
        assert_eq!(mip_level(256, 144, 256, 144), 0);
        assert_eq!(mip_count(3840, 2160), 12);
        assert_eq!(mip_count(1, 1), 1);
    }

    #[test]
    fn every_source_pixel_counts_in_the_luma_frame() {
        // 4×2 BGRA: left half white, right half black.
        let mut px = Vec::new();
        for _ in 0..2 {
            px.extend_from_slice(&[255, 255, 255, 255, 255, 255, 255, 255]);
            px.extend_from_slice(&[0, 0, 0, 255, 0, 0, 0, 255]);
        }
        assert_eq!(luma_box(&px, 4, 2, 16, 2, 1), [255, 0]);
        assert_eq!(luma_box(&px, 4, 2, 16, 1, 1), [127]);
        // Rows may be padded.
        let mut padded = Vec::new();
        for row in px.chunks(16) {
            padded.extend_from_slice(row);
            padded.extend_from_slice(&[9; 8]);
        }
        assert_eq!(luma_box(&padded, 4, 2, 24, 2, 1), [255, 0]);
        // Pure green is brighter than pure blue (BT.601).
        let g = luma_box(&[0, 255, 0, 255], 1, 1, 4, 1, 1)[0];
        let b = luma_box(&[255, 0, 0, 255], 1, 1, 4, 1, 1)[0];
        assert!(g > 140 && b < 40, "{g} {b}");
    }

    #[test]
    fn dirty_rects_become_hints_rounded_outward() {
        let hints = scale_hints(
            &[(0, 0, 10, 10), (1900, 1070, 1920, 1080), (5, 5, 5, 9)],
            (1920, 1080),
            (256, 144),
        );
        assert_eq!(hints, [IRect::new(0, 0, 2, 2), IRect::new(253, 142, 3, 2)]);
    }

    #[test]
    fn the_overlay_draws_at_the_monitors_scale_and_maps_back() {
        let space = OverlaySpace {
            origin: Point::new(-1920.0, 0.0),
            scale: 1.5,
        };
        let r = Rect::new(-1920.0 + 300.0, 150.0, 600.0, 30.0);
        let s = space.to_scene(r);
        assert_eq!(s, Rect::new(200.0, 100.0, 400.0, 20.0));
        assert_eq!(space.to_screen(s), r);
        assert_eq!(
            space.point_to_scene(Point::new(-1920.0, 3.0)),
            Point::new(0.0, 2.0)
        );
    }

    #[test]
    fn commands_reach_the_overlay_in_its_points() {
        use deskmage_core::platform::{PillMode, ReviewCard};
        let space = OverlaySpace {
            origin: Point::new(-100.0, 0.0),
            scale: 2.0,
        };
        let cursor = space.command(OverlayCommand::Cursor {
            at: Point::new(100.0, 40.0),
            visible: true,
        });
        assert_eq!(
            cursor,
            OverlayCommand::Cursor {
                at: Point::new(100.0, 20.0),
                visible: true
            }
        );
        let lit = space.command(OverlayCommand::Highlight {
            id: 3,
            rect: Rect::new(-100.0, 0.0, 20.0, 10.0),
            label: Some("Send".into()),
        });
        assert_eq!(
            lit,
            OverlayCommand::Highlight {
                id: 3,
                rect: Rect::new(0.0, 0.0, 10.0, 5.0),
                label: Some("Send".into())
            }
        );
        let card = |target| ReviewCard {
            request_id: 9,
            title: "Delete?".into(),
            detail: String::new(),
            target,
        };
        assert_eq!(
            space.command(OverlayCommand::Review {
                card: Some(card(Some(Rect::new(0.0, 0.0, 4.0, 4.0))))
            }),
            OverlayCommand::Review {
                card: Some(card(Some(Rect::new(50.0, 0.0, 2.0, 2.0))))
            }
        );
        // Commands without coordinates are untouched.
        let pill = OverlayCommand::Pill {
            mode: PillMode::Listening,
            text: "hi".into(),
        };
        assert_eq!(space.command(pill.clone()), pill);
        assert_eq!(
            space.command(OverlayCommand::Review { card: None }),
            OverlayCommand::Review { card: None }
        );
    }

    #[test]
    fn displays_are_numbered_as_windows_numbers_them() {
        assert_eq!(display_id(r"\\.\DISPLAY1", 0), 1);
        assert_eq!(display_id(r"\\.\DISPLAY12", 0), 12);
        assert_eq!(display_id("weird", 2), 3);
        assert_eq!(display_id(r"\\.\DISPLAY0", 4), 5);
    }

    #[test]
    fn a_rotated_image_is_turned_to_the_desktop() {
        // 3 × 2:  1 2 3
        //         4 5 6
        let img = [1, 2, 3, 4, 5, 6];
        assert_eq!(rotate(&img, 3, 2, Rotation::None), (img.to_vec(), 3, 2));
        assert_eq!(
            rotate(&img, 3, 2, Rotation::Half),
            (vec![6, 5, 4, 3, 2, 1], 3, 2)
        );
        // Clockwise: 4 1 / 5 2 / 6 3.
        assert_eq!(
            rotate(&img, 3, 2, Rotation::Clockwise90),
            (vec![4, 1, 5, 2, 6, 3], 2, 3)
        );
        // Counterclockwise: 3 6 / 2 5 / 1 4.
        assert_eq!(
            rotate(&img, 3, 2, Rotation::Clockwise270),
            (vec![3, 6, 2, 5, 1, 4], 2, 3)
        );
        assert_eq!(Rotation::from_dxgi(2), Rotation::Clockwise90);
        assert_eq!(Rotation::from_dxgi(0), Rotation::None);
    }

    #[test]
    fn rgba_becomes_bgra() {
        let mut px = [1, 2, 3, 4, 5, 6, 7, 8];
        rgba_to_bgra(&mut px);
        assert_eq!(px, [3, 2, 1, 4, 7, 6, 5, 8]);
    }
}
