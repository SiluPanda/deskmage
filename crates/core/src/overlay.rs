//! The overlay that deskmage draws itself, on the platforms whose overlay
//! is a plain transparent window (Linux, Windows): what is on it, where,
//! and its pixels. macOS draws the same scene with Core Animation, and
//! the layout here follows it: the mode pill, the agent's cursor,
//! guide-mode highlights, and the review card with its spotlight.
//!
//! The scene is in global points. A surface maps them to its pixels by
//! its origin and scale, and renders by region, so a cursor step repaints
//! a few hundred pixels, not the screen.
//!
//! The review card decides nothing by itself: a click counts only on one
//! of its two buttons, only [`DWELL`] after it appeared (a click already
//! in flight is not a decision), and the backend passes only physical
//! clicks. Its frame is a guard rect: synthetic input never clicks it.
//!
//! Where there is no menu bar to resume from (Linux, Windows), a paused or
//! stopped pill is the resume control, on the same terms: a physical
//! click, after the dwell, on a rectangle synthetic input never clicks.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ab_glyph::{Font as _, FontVec, PxScale, ScaleFont};
use tiny_skia::{FillRule, LineCap, LineJoin, Paint, PathBuilder, Stroke, Transform};

use crate::geometry::{IRect, Point, Rect};
use crate::platform::{OverlayCommand, PillMode, ReviewCard, ReviewDecision};

/// A rendered region: premultiplied RGBA.
pub use tiny_skia::Pixmap;

/// The review card's size (points), as on macOS.
pub const CARD: (f64, f64) = (380.0, 168.0);
/// A click on the card counts only this long after it appeared.
pub const DWELL: Duration = Duration::from_millis(350);
/// The pill's distance from the top of the primary screen, below the
/// panels desktops put there.
pub const PILL_TOP: f64 = 44.0;

/// A colour, alpha not premultiplied.
type Rgba = [u8; 4];

const ACCENT: Rgba = [64, 140, 255, 255];
const DANGER: Rgba = [255, 107, 51, 255];
const WHITE: Rgba = [255, 255, 255, 255];

fn alpha(c: Rgba, a: u8) -> Rgba {
    [c[0], c[1], c[2], a]
}

/// The pill's dot, by mode (the system colours macOS uses).
pub fn mode_color(mode: PillMode) -> [u8; 4] {
    match mode {
        PillMode::Listening => [10, 132, 255, 255],
        PillMode::Thinking => [191, 90, 242, 255],
        PillMode::Guide => [64, 200, 224, 255],
        PillMode::Act => [48, 209, 88, 255],
        PillMode::Review => DANGER,
        PillMode::Paused => [255, 214, 10, 255],
        PillMode::Stopped => [255, 69, 58, 255],
        PillMode::Idle => [142, 142, 147, 255],
    }
}

fn mode_name(mode: PillMode) -> &'static str {
    match mode {
        PillMode::Idle => "Idle",
        PillMode::Listening => "Listening",
        PillMode::Thinking => "Thinking",
        PillMode::Guide => "Guide",
        PillMode::Act => "Act",
        PillMode::Review => "Review",
        PillMode::Paused => "Paused",
        PillMode::Stopped => "Stopped",
    }
}

/// Text widths, for layout.
pub trait Measure {
    /// The width of `text` at `size` (points).
    fn width(&self, text: &str, size: f64, bold: bool) -> f64;
}

/// A system font, regular and (where there is one) bold. None is
/// bundled: the overlay uses what the desktop has.
pub struct Font {
    regular: FontVec,
    bold: Option<FontVec>,
}

/// Font files looked for, best first: regular and bold.
const FONTS: [(&str, Option<&str>); 10] = [
    ("DejaVuSans.ttf", Some("DejaVuSans-Bold.ttf")),
    ("NotoSans-Regular.ttf", Some("NotoSans-Bold.ttf")),
    (
        "LiberationSans-Regular.ttf",
        Some("LiberationSans-Bold.ttf"),
    ),
    ("Ubuntu-R.ttf", Some("Ubuntu-B.ttf")),
    ("Cantarell-VF.otf", None),
    ("FreeSans.ttf", Some("FreeSansBold.ttf")),
    ("segoeui.ttf", Some("segoeuib.ttf")),
    ("arial.ttf", Some("arialbd.ttf")),
    ("Arial.ttf", Some("Arial Bold.ttf")),
    ("Helvetica.ttc", None),
];

impl Font {
    pub fn from_bytes(regular: Vec<u8>, bold: Option<Vec<u8>>) -> Option<Font> {
        Some(Font {
            regular: FontVec::try_from_vec(regular).ok()?,
            bold: bold.and_then(|b| FontVec::try_from_vec(b).ok()),
        })
    }

    /// The font directories of Linux, Windows and macOS.
    pub fn system_dirs() -> Vec<PathBuf> {
        let mut dirs = vec![
            PathBuf::from("/usr/share/fonts"),
            PathBuf::from("/usr/local/share/fonts"),
            PathBuf::from("/System/Library/Fonts/Supplemental"),
            PathBuf::from("/System/Library/Fonts"),
            PathBuf::from("/Library/Fonts"),
        ];
        let windir =
            std::env::var_os("WINDIR").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
        dirs.push(windir.join("Fonts"));
        dirs
    }

    /// The best known font in `dirs` (searched four levels deep).
    pub fn find(dirs: &[PathBuf]) -> Option<(PathBuf, Option<PathBuf>)> {
        let mut found: BTreeMap<String, PathBuf> = BTreeMap::new();
        fn walk(dir: &Path, depth: u32, found: &mut BTreeMap<String, PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for e in entries.flatten() {
                let path = e.path();
                if path.is_dir() {
                    if depth > 0 {
                        walk(&path, depth - 1, found);
                    }
                } else if let Some(name) = path.file_name().and_then(|n| n.to_str())
                    && FONTS.iter().any(|(r, b)| *r == name || *b == Some(name))
                {
                    found.entry(name.to_string()).or_insert(path);
                }
            }
        }
        for d in dirs {
            walk(d, 4, &mut found);
        }
        FONTS.iter().find_map(|(r, b)| {
            let regular = found.get(*r)?.clone();
            Some((regular, b.and_then(|b| found.get(b).cloned())))
        })
    }

    /// The desktop's font, if it has one deskmage knows.
    pub fn system() -> Option<Font> {
        let (regular, bold) = Self::find(&Self::system_dirs())?;
        let bold = bold.and_then(|b| std::fs::read(b).ok());
        Self::from_bytes(std::fs::read(regular).ok()?, bold)
    }

    fn face(&self, bold: bool) -> &FontVec {
        if bold {
            self.bold.as_ref().unwrap_or(&self.regular)
        } else {
            &self.regular
        }
    }
}

/// The scale that makes `face`'s em `size` high, which is what a font size
/// means. `PxScale` itself is the height of a whole line.
fn em(face: &FontVec, size: f64) -> PxScale {
    let line = face
        .units_per_em()
        .map_or(1.0, |em| face.height_unscaled() / em);
    PxScale::from(size as f32 * line)
}

impl Measure for Font {
    fn width(&self, text: &str, size: f64, bold: bool) -> f64 {
        let face = self.face(bold);
        let face = face.as_scaled(em(face, size));
        let mut w = 0.0;
        let mut prev = None;
        for c in text.chars() {
            let id = face.glyph_id(c);
            if let Some(p) = prev {
                w += face.kern(p, id);
            }
            w += face.h_advance(id);
            prev = Some(id);
        }
        f64::from(w)
    }
}

/// `text`, shortened with an ellipsis to fit `max` points.
pub fn fit(m: &dyn Measure, text: &str, size: f64, bold: bool, max: f64) -> String {
    if m.width(text, size, bold) <= max {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut n = chars.len();
    while n > 0 {
        n -= 1;
        let s: String = chars[..n].iter().collect::<String>().trim_end().to_string() + "…";
        if m.width(&s, size, bold) <= max {
            return s;
        }
    }
    "…".to_string()
}

/// `text` in lines of at most `max` points, at most `lines` of them; the
/// last ends with an ellipsis if text is left over.
pub fn wrap(
    m: &dyn Measure,
    text: &str,
    size: f64,
    bold: bool,
    max: f64,
    lines: usize,
) -> Vec<String> {
    let width = |s: &str| m.width(s, size, bold);
    let mut out: Vec<String> = Vec::new();
    let mut line = String::new();
    let mut overflow = false;
    'words: for word in text.split_whitespace() {
        let tried = if line.is_empty() {
            word.to_string()
        } else {
            format!("{line} {word}")
        };
        if width(&tried) <= max {
            line = tried;
            continue;
        }
        if !line.is_empty() {
            out.push(std::mem::take(&mut line));
        }
        // A word wider than a line is broken where it must be.
        let mut rest: Vec<char> = word.chars().collect();
        loop {
            if out.len() >= lines {
                overflow = true;
                break 'words;
            }
            let all: String = rest.iter().collect();
            if width(&all) <= max {
                line = all;
                break;
            }
            let mut n = rest.len();
            while n > 1 && width(&rest[..n].iter().collect::<String>()) > max {
                n -= 1;
            }
            out.push(rest[..n].iter().collect());
            rest.drain(..n);
        }
    }
    if !line.is_empty() {
        if out.len() < lines {
            out.push(line);
        } else {
            overflow = true;
        }
    }
    if overflow && let Some(last) = out.last_mut() {
        *last = fit(m, &format!("{last} …"), size, bold, max);
    }
    out
}

/// The agent's cursor: a critically damped spring toward its target.
#[derive(Clone, Copy, Debug)]
struct Cursor {
    pos: Point,
    vel: (f64, f64),
    target: Point,
    moving: bool,
}

/// The arrow, tip at the origin, y down (as on macOS).
const ARROW: [(f64, f64); 7] = [
    (0.0, 0.0),
    (0.0, 18.0),
    (4.6, 13.8),
    (7.8, 20.6),
    (10.6, 19.4),
    (7.4, 12.8),
    (13.2, 12.8),
];

fn cursor_bounds(p: Point) -> Rect {
    Rect::new(p.x - 4.0, p.y - 4.0, 22.0, 30.0)
}

#[derive(Clone, Debug)]
struct Highlight {
    rect: Rect,
    label: Option<String>,
}

/// A highlight's parts: the ring, the label's bubble and its arrow.
#[derive(Clone, Debug, PartialEq)]
pub struct HighlightLayout {
    pub ring: Rect,
    pub bubble: Option<(Rect, String, Point, Point)>,
}

impl HighlightLayout {
    fn bounds(&self) -> Rect {
        let mut b = self.ring.outset(3.0);
        if let Some((r, _, from, to)) = &self.bubble {
            b = b.union(&r.outset(2.0));
            let (x0, x1) = (from.x.min(to.x), from.x.max(to.x));
            let (y0, y1) = (from.y.min(to.y), from.y.max(to.y));
            b = b.union(&Rect::new(x0, y0, x1 - x0, y1 - y0).outset(8.0));
        }
        b
    }
}

/// A review card on screen.
#[derive(Clone, Debug)]
pub struct Card {
    pub card: ReviewCard,
    pub frame: Rect,
    pub cancel: Rect,
    pub proceed: Rect,
    /// The screen it is on, which its spotlight dims.
    pub screen: Rect,
    shown: Instant,
}

impl Card {
    fn bounds(&self) -> Rect {
        if self.card.target.is_some() {
            self.screen
        } else {
            self.frame.outset(2.0)
        }
    }
}

/// Where a card goes: by its target (below it if there is room, else
/// above), or high in the middle of the primary screen.
pub fn place_card(screens: &[Rect], target: Option<Rect>) -> (Rect, Rect) {
    let screen = target
        .and_then(|t| screens.iter().find(|s| s.contains(t.center())))
        .or(screens.first())
        .copied()
        .unwrap_or(Rect::new(0.0, 0.0, 1280.0, 800.0));
    let b = screen.outset(-12.0);
    let (w, h) = CARD;
    let (x, y) = match target {
        Some(t) => {
            let below = t.max_y() + 14.0 + h < b.max_y();
            (
                (t.center().x - w / 2.0).max(b.x).min(b.max_x() - w),
                if below {
                    t.max_y() + 14.0
                } else {
                    (t.y - 14.0 - h).max(b.y)
                },
            )
        }
        None => (b.center().x - w / 2.0, b.y + 110.0),
    };
    (Rect::new(x, y, w, h), screen)
}

/// A physical click the overlay acted on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Click {
    /// On a review card's button.
    Review(ReviewDecision),
    /// On a paused or stopped pill: the user wants the agent back.
    Resume,
}

/// What the overlay shows.
pub struct Scene {
    /// The surface: the global points it covers and its pixels per point.
    surface: Rect,
    scale: f64,
    /// Displays, primary first.
    screens: Vec<Rect>,
    pill: Option<(PillMode, String)>,
    /// Where the pill is, and since when it resumes (paused or stopped).
    pill_at: Option<Rect>,
    resumable_since: Option<Instant>,
    cursor: Option<Cursor>,
    highlights: BTreeMap<u32, Highlight>,
    card: Option<Card>,
    /// How long a card or a resuming pill waits before a click counts.
    dwell: Duration,
}

impl Scene {
    pub fn new(surface: Rect, scale: f64, screens: Vec<Rect>) -> Scene {
        Scene {
            surface,
            scale,
            screens: if screens.is_empty() {
                vec![surface]
            } else {
                screens
            },
            pill: None,
            pill_at: None,
            resumable_since: None,
            cursor: None,
            highlights: BTreeMap::new(),
            card: None,
            dwell: DWELL,
        }
    }

    /// Change the dwell ([`DWELL`] by default).
    pub fn set_dwell(&mut self, dwell: Duration) {
        self.dwell = dwell;
    }

    pub fn surface(&self) -> Rect {
        self.surface
    }

    /// The whole surface, in its pixels.
    pub fn pixels(&self) -> IRect {
        IRect::new(
            0,
            0,
            (self.surface.w * self.scale).round() as u32,
            (self.surface.h * self.scale).round() as u32,
        )
    }

    /// `r`'s pixels on the surface, rounded outward and clipped to it.
    pub fn to_pixels(&self, r: Rect) -> Option<IRect> {
        let s = self.scale;
        let full = self.pixels();
        let x0 = (((r.x - self.surface.x) * s).floor()).max(0.0);
        let y0 = (((r.y - self.surface.y) * s).floor()).max(0.0);
        let x1 = (((r.max_x() - self.surface.x) * s).ceil()).min(f64::from(full.w));
        let y1 = (((r.max_y() - self.surface.y) * s).ceil()).min(f64::from(full.h));
        (x1 > x0 && y1 > y0)
            .then(|| IRect::new(x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32))
    }

    /// The global points of surface pixel `(x, y)`.
    pub fn to_point(&self, x: f64, y: f64) -> Point {
        Point::new(
            self.surface.x + x / self.scale,
            self.surface.y + y / self.scale,
        )
    }

    pub fn card(&self) -> Option<&Card> {
        self.card.as_ref()
    }

    /// Regions synthetic input must never click: the card, and a pill
    /// that resumes.
    pub fn guard_rects(&self) -> Vec<Rect> {
        let mut out: Vec<Rect> = self.card.iter().map(|c| c.frame).collect();
        if self.resumable_since.is_some() {
            out.extend(self.pill_at);
        }
        out
    }

    /// Does a click on the pill resume the agent (it is paused or stopped)?
    pub fn resumable(&self) -> bool {
        self.resumable_since.is_some()
    }

    /// Where the overlay takes clicks (everywhere else they pass through).
    pub fn input_rects(&self) -> Vec<Rect> {
        self.guard_rects()
    }

    /// Every region something is drawn in.
    pub fn drawn(&self, m: &dyn Measure) -> Vec<Rect> {
        let mut out = Vec::new();
        out.extend(self.pill_rect(m).map(|r| r.outset(2.0)));
        out.extend(self.cursor.map(|c| cursor_bounds(c.pos)));
        out.extend(
            self.highlights
                .keys()
                .filter_map(|id| self.highlight_layout(*id, m))
                .map(|l| l.bounds()),
        );
        out.extend(self.card.as_ref().map(Card::bounds));
        out
    }

    pub fn pill_rect(&self, m: &dyn Measure) -> Option<Rect> {
        let (mode, text) = self.pill.as_ref()?;
        let shown = self.pill_text(*mode, text, m);
        let w = (m.width(&shown, 13.0, false).ceil() + 46.0).min(520.0);
        let p = self.screens[0];
        Some(Rect::new(p.center().x - w / 2.0, p.y + PILL_TOP, w, 32.0))
    }

    fn pill_text(&self, mode: PillMode, text: &str, m: &dyn Measure) -> String {
        let shown = if text.is_empty() {
            mode_name(mode)
        } else {
            text
        };
        fit(m, shown, 13.0, false, 520.0 - 46.0)
    }

    fn screen_of(&self, p: Point) -> Rect {
        self.screens
            .iter()
            .find(|s| s.contains(p))
            .copied()
            .unwrap_or(self.screens[0])
    }

    pub fn highlight_layout(&self, id: u32, m: &dyn Measure) -> Option<HighlightLayout> {
        let h = self.highlights.get(&id)?;
        let ring = h.rect.outset(5.0);
        let bubble = h.label.as_ref().filter(|l| !l.is_empty()).map(|label| {
            let screen = self.screen_of(ring.center());
            let label = fit(m, label, 13.0, true, screen.w - 40.0);
            let bw = m.width(&label, 13.0, true).ceil() + 20.0;
            let bh = 26.0;
            let above = ring.y - bh - 18.0 > screen.y + 4.0;
            let by = if above {
                ring.y - bh - 18.0
            } else {
                ring.max_y() + 18.0
            };
            let bx = (ring.center().x - bw / 2.0)
                .max(screen.x + 4.0)
                .min(screen.max_x() - bw - 4.0);
            let r = Rect::new(bx, by, bw, bh);
            let from = Point::new(r.center().x, if above { r.max_y() } else { r.y });
            let to = Point::new(
                ring.center().x,
                if above {
                    ring.y - 2.0
                } else {
                    ring.max_y() + 2.0
                },
            );
            (r, label, from, to)
        });
        Some(HighlightLayout { ring, bubble })
    }

    /// Apply `cmd`; returns the region to repaint.
    pub fn apply(&mut self, cmd: OverlayCommand, now: Instant, m: &dyn Measure) -> Option<Rect> {
        match cmd {
            OverlayCommand::Pill { mode, text } => {
                let old = self.pill_rect(m);
                let resumes = matches!(mode, PillMode::Paused | PillMode::Stopped);
                self.pill = (!(mode == PillMode::Idle && text.is_empty())).then_some((mode, text));
                let new = self.pill_rect(m);
                self.pill_at = new;
                // The dwell runs from when it became a control, not from
                // each change of its text.
                self.resumable_since = match (resumes, self.resumable_since) {
                    (false, _) => None,
                    (true, Some(t)) => Some(t),
                    (true, None) => Some(now),
                };
                join(old.map(|r| r.outset(2.0)), new.map(|r| r.outset(2.0)))
            }
            OverlayCommand::Cursor { at, visible } => {
                let old = self.cursor.map(|c| cursor_bounds(c.pos));
                if !visible || !at.is_finite() {
                    self.cursor = None;
                    return old;
                }
                let c = self.cursor.get_or_insert(Cursor {
                    // First appearance: from a little way off, so the
                    // motion reads.
                    pos: Point::new(at.x - 40.0, at.y - 40.0),
                    vel: (0.0, 0.0),
                    target: at,
                    moving: true,
                });
                c.target = at;
                c.moving = true;
                join(old, Some(cursor_bounds(c.pos)))
            }
            OverlayCommand::Highlight { id, rect, label } => {
                let old = self.highlight_layout(id, m).map(|l| l.bounds());
                self.highlights.insert(id, Highlight { rect, label });
                join(old, self.highlight_layout(id, m).map(|l| l.bounds()))
            }
            OverlayCommand::ClearHighlights => {
                let all = self
                    .highlights
                    .keys()
                    .filter_map(|id| self.highlight_layout(*id, m))
                    .map(|l| l.bounds())
                    .reduce(|a, b| a.union(&b));
                self.highlights.clear();
                all
            }
            OverlayCommand::Review { card } => {
                let old = self.card.as_ref().map(Card::bounds);
                self.card = card.map(|card| {
                    let (frame, screen) = place_card(&self.screens, card.target);
                    let (w, h) = CARD;
                    Card {
                        cancel: Rect::new(
                            frame.x + w - 18.0 - 2.0 * 104.0 - 10.0,
                            frame.y + h - 50.0,
                            104.0,
                            34.0,
                        ),
                        proceed: Rect::new(
                            frame.x + w - 18.0 - 104.0,
                            frame.y + h - 50.0,
                            104.0,
                            34.0,
                        ),
                        frame,
                        screen,
                        card,
                        shown: now,
                    }
                });
                join(old, self.card.as_ref().map(Card::bounds))
            }
        }
    }

    /// Is the cursor still on its way?
    pub fn animating(&self) -> bool {
        self.cursor.is_some_and(|c| c.moving)
    }

    /// Move the cursor `dt` along; returns the region to repaint.
    pub fn advance(&mut self, dt: Duration) -> Option<Rect> {
        let c = self.cursor.as_mut().filter(|c| c.moving)?;
        let old = cursor_bounds(c.pos);
        let w = 22.0;
        let mut left = dt.as_secs_f64().clamp(0.0, 0.1);
        while left > 0.0 {
            let h = left.min(1.0 / 240.0);
            let ax = -w * w * (c.pos.x - c.target.x) - 2.0 * w * c.vel.0;
            let ay = -w * w * (c.pos.y - c.target.y) - 2.0 * w * c.vel.1;
            c.vel.0 += ax * h;
            c.vel.1 += ay * h;
            c.pos.x += c.vel.0 * h;
            c.pos.y += c.vel.1 * h;
            left -= h;
        }
        if c.pos.distance(c.target) < 0.3 && c.vel.0.hypot(c.vel.1) < 3.0 {
            c.pos = c.target;
            c.vel = (0.0, 0.0);
            c.moving = false;
        }
        Some(old.union(&cursor_bounds(c.pos)))
    }

    pub fn cursor(&self) -> Option<Point> {
        self.cursor.map(|c| c.pos)
    }

    /// Is the card taking decisions yet?
    pub fn armed(&self, now: Instant) -> bool {
        self.card
            .as_ref()
            .is_some_and(|c| now.duration_since(c.shown) >= self.dwell)
    }

    /// A physical click at `at`: a decision if it is on an armed card's
    /// button (the card then goes away, and the region to repaint comes
    /// with it), or a resume if it is on a paused or stopped pill shown
    /// for the dwell.
    pub fn click(&mut self, at: Point, now: Instant) -> Option<(Click, Rect)> {
        if self.card.is_none() {
            let since = self.resumable_since?;
            let on = self.pill_at.is_some_and(|r| r.contains(at));
            return (on && now.duration_since(since) >= self.dwell)
                .then(|| (Click::Resume, self.pill_at.unwrap_or_default()));
        }
        if !self.armed(now) {
            return None;
        }
        let c = self.card.as_ref()?;
        let id = c.card.request_id;
        let d = if c.proceed.contains(at) {
            ReviewDecision::Continue(id)
        } else if c.cancel.contains(at) {
            ReviewDecision::Cancel(id)
        } else {
            return None;
        };
        let dirty = c.bounds();
        self.card = None;
        Some((Click::Review(d), dirty))
    }

    /// The pixels of `region` (surface pixels), premultiplied RGBA.
    pub fn render(&self, region: IRect, font: &Font) -> Option<Pixmap> {
        let mut pm = Pixmap::new(region.w, region.h)?;
        let s = self.scale;
        let area = Rect::new(
            self.surface.x + f64::from(region.x) / s,
            self.surface.y + f64::from(region.y) / s,
            f64::from(region.w) / s,
            f64::from(region.h) / s,
        );
        let mut p = Painter {
            pm: &mut pm,
            t: Transform::from_row(
                s as f32,
                0.0,
                0.0,
                s as f32,
                (-(self.surface.x * s) - f64::from(region.x)) as f32,
                (-(self.surface.y * s) - f64::from(region.y)) as f32,
            ),
            origin: (
                self.surface.x * s + f64::from(region.x),
                self.surface.y * s + f64::from(region.y),
            ),
            scale: s,
            font,
        };
        // Bottom to top: spotlight, highlights, card, pill, cursor.
        if let Some(c) = &self.card
            && let Some(t) = c.card.target
            && c.screen.intersects(&area)
        {
            let hole = t.outset(6.0);
            let mut pb = PathBuilder::new();
            pb.push_rect(rect(c.screen)?);
            rounded(&mut pb, hole, 8.0);
            if let Some(path) = pb.finish() {
                p.fill(&path, [0, 0, 0, 71], FillRule::EvenOdd);
            }
            p.stroke_rounded(hole, 8.0, DANGER, 3.0);
        }
        for id in self.highlights.keys() {
            let Some(l) = self.highlight_layout(*id, font) else {
                continue;
            };
            if !l.bounds().intersects(&area) {
                continue;
            }
            p.fill_rounded(l.ring, 8.0, alpha(ACCENT, 26));
            p.stroke_rounded(l.ring, 8.0, ACCENT, 3.0);
            if let Some((b, label, from, to)) = &l.bubble {
                let mut pb = PathBuilder::new();
                pb.move_to(from.x as f32, from.y as f32);
                pb.line_to(to.x as f32, to.y as f32);
                let ang = (to.y - from.y).atan2(to.x - from.x);
                for d in [-0.5f64, 0.5] {
                    pb.move_to(to.x as f32, to.y as f32);
                    pb.line_to(
                        (to.x - 8.0 * (ang + d).cos()) as f32,
                        (to.y - 8.0 * (ang + d).sin()) as f32,
                    );
                }
                if let Some(path) = pb.finish() {
                    p.stroke(&path, ACCENT, 2.5);
                }
                p.fill_rounded(*b, b.h / 2.0, ACCENT);
                p.text_centered(label, *b, 13.0, true, WHITE);
            }
        }
        if let Some(c) = &self.card
            && c.frame.outset(2.0).intersects(&area)
        {
            let f = c.frame;
            p.fill_rounded(f, 14.0, [28, 28, 32, 245]);
            p.stroke_rounded(f.outset(-0.5), 14.0, [255, 255, 255, 40], 1.0);
            let (x, w) = (f.x + 18.0, f.w - 36.0);
            let title = wrap(font, &c.card.title, 15.0, true, w, 2);
            let mut y = f.y + if title.len() > 1 { 15.0 } else { 20.0 };
            for line in &title {
                p.text(line, x, y, 15.0, true, WHITE);
                y += 19.0;
            }
            y += 7.0;
            for line in wrap(font, &c.card.detail, 12.0, false, w, 3) {
                p.text(&line, x, y, 12.0, false, [255, 255, 255, 199]);
                y += 16.0;
            }
            p.fill_rounded(c.cancel, 8.0, [255, 255, 255, 36]);
            p.text_centered("Cancel", c.cancel, 13.0, true, WHITE);
            p.fill_rounded(c.proceed, 8.0, DANGER);
            p.text_centered("Continue", c.proceed, 13.0, true, WHITE);
        }
        if let Some((mode, text)) = &self.pill
            && let Some(r) = self.pill_rect(font)
            && r.outset(2.0).intersects(&area)
        {
            p.fill_rounded(r, 16.0, [20, 20, 20, 219]);
            if let Some(dot) =
                PathBuilder::from_circle((r.x + 19.0) as f32, (r.y + 16.0) as f32, 5.0)
            {
                p.fill(&dot, mode_color(*mode), FillRule::Winding);
            }
            let shown = self.pill_text(*mode, text, font);
            p.text(&shown, r.x + 32.0, r.y + 8.0, 13.0, false, WHITE);
        }
        if let Some(c) = self.cursor
            && cursor_bounds(c.pos).intersects(&area)
        {
            let arrow = |dx: f64, dy: f64| {
                let mut pb = PathBuilder::new();
                for (i, (x, y)) in ARROW.iter().enumerate() {
                    let (x, y) = ((c.pos.x + x + dx) as f32, (c.pos.y + y + dy) as f32);
                    if i == 0 {
                        pb.move_to(x, y)
                    } else {
                        pb.line_to(x, y)
                    }
                }
                pb.close();
                pb.finish()
            };
            if let Some(shadow) = arrow(0.0, 1.0) {
                p.fill(&shadow, [0, 0, 0, 89], FillRule::Winding);
            }
            if let Some(path) = arrow(0.0, 0.0) {
                p.fill(&path, ACCENT, FillRule::Winding);
                p.stroke(&path, WHITE, 1.6);
            }
        }
        Some(pm)
    }
}

fn join(a: Option<Rect>, b: Option<Rect>) -> Option<Rect> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.union(&b)),
        (a, b) => a.or(b),
    }
}

fn rect(r: Rect) -> Option<tiny_skia::Rect> {
    tiny_skia::Rect::from_xywh(r.x as f32, r.y as f32, r.w as f32, r.h as f32)
}

/// A rounded rectangle, as a sub-path.
fn rounded(pb: &mut PathBuilder, r: Rect, radius: f64) {
    let rad = radius.min(r.w / 2.0).min(r.h / 2.0).max(0.0);
    let k = rad * (1.0 - 0.552_284_75);
    let (x0, y0, x1, y1) = (r.x, r.y, r.max_x(), r.max_y());
    let f = |v: f64| v as f32;
    pb.move_to(f(x0 + rad), f(y0));
    pb.line_to(f(x1 - rad), f(y0));
    pb.cubic_to(f(x1 - k), f(y0), f(x1), f(y0 + k), f(x1), f(y0 + rad));
    pb.line_to(f(x1), f(y1 - rad));
    pb.cubic_to(f(x1), f(y1 - k), f(x1 - k), f(y1), f(x1 - rad), f(y1));
    pb.line_to(f(x0 + rad), f(y1));
    pb.cubic_to(f(x0 + k), f(y1), f(x0), f(y1 - k), f(x0), f(y1 - rad));
    pb.line_to(f(x0), f(y0 + rad));
    pb.cubic_to(f(x0), f(y0 + k), f(x0 + k), f(y0), f(x0 + rad), f(y0));
    pb.close();
}

struct Painter<'a> {
    pm: &'a mut Pixmap,
    t: Transform,
    /// The region's top-left, in surface pixels (for text).
    origin: (f64, f64),
    scale: f64,
    font: &'a Font,
}

fn paint(c: Rgba) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color_rgba8(c[0], c[1], c[2], c[3]);
    p.anti_alias = true;
    p
}

impl Painter<'_> {
    fn fill(&mut self, path: &tiny_skia::Path, c: Rgba, rule: FillRule) {
        self.pm.fill_path(path, &paint(c), rule, self.t, None);
    }

    fn stroke(&mut self, path: &tiny_skia::Path, c: Rgba, width: f64) {
        let stroke = Stroke {
            width: width as f32,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        self.pm.stroke_path(path, &paint(c), &stroke, self.t, None);
    }

    fn fill_rounded(&mut self, r: Rect, radius: f64, c: Rgba) {
        let mut pb = PathBuilder::new();
        rounded(&mut pb, r, radius);
        if let Some(path) = pb.finish() {
            self.fill(&path, c, FillRule::Winding);
        }
    }

    fn stroke_rounded(&mut self, r: Rect, radius: f64, c: Rgba, width: f64) {
        let mut pb = PathBuilder::new();
        rounded(&mut pb, r, radius);
        if let Some(path) = pb.finish() {
            self.stroke(&path, c, width);
        }
    }

    fn text_centered(&mut self, text: &str, r: Rect, size: f64, bold: bool, c: Rgba) {
        let w = self.font.width(text, size, bold);
        let top = r.y + (r.h - size * 1.2) / 2.0;
        self.text(text, r.center().x - w / 2.0, top, size, bold, c);
    }

    /// `text` with its line box's top-left at `(x, top)` (global points).
    fn text(&mut self, text: &str, x: f64, top: f64, size: f64, bold: bool, c: Rgba) {
        let s = self.scale;
        let face = self.font.face(bold);
        let scale = em(face, size * s);
        let sf = face.as_scaled(scale);
        let line = f64::from(sf.ascent() - sf.descent());
        // Centre the face's own line in the 1.2em box.
        let baseline =
            (top * s - self.origin.1) + (size * 1.2 * s - line) / 2.0 + f64::from(sf.ascent());
        let mut pen = x * s - self.origin.0;
        let mut prev = None;
        let (w, h) = (self.pm.width() as i32, self.pm.height() as i32);
        for ch in text.chars() {
            let id = sf.glyph_id(ch);
            if let Some(p) = prev {
                pen += f64::from(sf.kern(p, id));
            }
            let g = id.with_scale_and_position(scale, ab_glyph::point(pen as f32, baseline as f32));
            pen += f64::from(sf.h_advance(id));
            prev = Some(id);
            let Some(o) = face.outline_glyph(g) else {
                continue;
            };
            let b = o.px_bounds();
            let data = self.pm.data_mut();
            o.draw(|gx, gy, cov| {
                let (px, py) = (b.min.x as i32 + gx as i32, b.min.y as i32 + gy as i32);
                if px < 0 || py < 0 || px >= w || py >= h {
                    return;
                }
                let a = f32::from(c[3]) / 255.0 * cov.clamp(0.0, 1.0);
                let i = (py as usize * w as usize + px as usize) * 4;
                for k in 0..3 {
                    data[i + k] =
                        (f32::from(c[k]) * a + f32::from(data[i + k]) * (1.0 - a)).round() as u8;
                }
                data[i + 3] = (255.0 * a + f32::from(data[i + 3]) * (1.0 - a)).round() as u8;
            });
        }
    }
}

#[cfg(test)]
mod tests;
